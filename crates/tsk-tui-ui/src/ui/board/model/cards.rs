//! Board model submodule: `cards`.

use std::time::Instant;

use uuid::Uuid;

use crate::context::InvocationSnapshot;
use crate::domain::DomainState;
use crate::ui::input::BoardIntent;

use super::super::cleanup_card::CleanupChoice;
use super::super::dispatch_card::DispatchChoice;
use super::super::selector::{CardCursor, OptionCard, OptionSelector};
use super::super::sync_card::{SyncChoice, SyncPrompt, SyncTrouble};
use super::super::typed_card::{TypedCard, TypedText};
use super::*;

/// One dispatched task on a cleanup card, captured before the modal opens.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CleanupRow {
    pub task_id: Uuid,
    pub number: u64,
    pub worktree: String,
    pub branch: String,
    pub base: String,
    pub dirty: bool,
    /// The uncommitted paths, for the card to name the first few.
    pub dirty_files: Vec<String>,
    /// Another worktree has the branch checked out: cleanup keeps it, merged or not.
    pub checked_out_elsewhere: bool,
    /// It worked in the project's own folder: cleanup only closes its pane.
    pub in_folder: bool,
    pub branch_merged: bool,
    pub workspace_exists: bool,
    pub warning: Option<String>,
    pub base_available: bool,
    /// The background fetch and ancestry recheck still running; the card shows `checking…`
    /// in place of the cached merged status until it lands.
    pub merge_check: Option<crate::dispatch::MergeCheck>,
    /// The dispatch record the card inspected. Cleanup touches the task only while this is
    /// still its record; `None` (a card built without one) never cleans.
    pub inspected: Option<crate::domain::Dispatch>,
    /// The background check landed without confirming anything (its ancestry query errored
    /// or timed out): the branch stays, whatever the refs on disk say later.
    pub check_failed: bool,
    /// The background check could not fetch this remote: the refs on disk confirm nothing,
    /// so the card says `not confirmed (offline)` and the branch stays.
    pub unreachable_remote: Option<String>,
    /// The row's pull request, through `gh`, and what `m` did with it.
    pub pr: CleanupPr,
}

/// A cleanup row's pull request: the card's lookup, then `m`'s merge.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct CleanupPr {
    /// The lookup still running off the event loop.
    pub probe: Option<crate::dispatch::PrProbe>,
    /// What the lookup found.
    pub landed: Option<crate::dispatch::pr::PrProbeResult>,
    /// `m` merged this PR: the row's cleanup fetches the base itself rather than trusting the
    /// card's pre-merge check, and gh's answer confirms a squash or rebase.
    pub merged: Option<crate::dispatch::MergeOutcome>,
    /// `m`'s merge failed: gh's reason, on one line. Nothing about the task changed.
    pub merge_failed: Option<String>,
}

impl CleanupRow {
    /// Copy a landed PR lookup onto the row. True when one landed.
    pub fn poll_pr(&mut self) -> bool {
        let Some(result) = self.pr.probe.as_ref().and_then(|probe| probe.take()) else {
            return false;
        };
        self.pr.probe = None;
        self.pr.landed = Some(result);
        true
    }

    /// `m` would merge this row: clean, not merged yet, with an open PR into the recorded base,
    /// and no other worktree holding the branch (its cleanup would keep it).
    pub fn mergeable(&self) -> bool {
        !self.dirty
            && !self.checked_out_elsewhere
            && self.pr.merged.is_none()
            && match (&self.pr.landed, &self.inspected) {
                (Some(landed), Some(record)) => {
                    crate::dispatch::pr::mergeable(&landed.lookup, record).is_ok()
                }
                _ => false,
            }
    }

    /// GitHub merged this exact branch tip, though ancestry reads unmerged (a squash or rebase).
    pub fn pr_merged_at_tip(&self) -> bool {
        let base = self
            .inspected
            .as_ref()
            .and_then(crate::dispatch::pr::record_base_branch);
        match (&self.pr.landed, base) {
            (Some(landed), Some(base)) => landed.merged_at_tip(&base),
            _ => false,
        }
    }

    /// The card's line about the PR: `None` without `gh`, so a card without it reads as before.
    pub fn pr_line(&self) -> Option<String> {
        use crate::dispatch::pr::{MergeRefusal, PrLookupError};
        if let Some(reason) = &self.pr.merge_failed {
            return Some(format!("merge failed: {reason}"));
        }
        if self.pr.probe.is_some() {
            return Some("checking pull request…".into());
        }
        let (landed, record) = (self.pr.landed.as_ref()?, self.inspected.as_ref()?);
        let number = match &landed.lookup {
            Ok(Some(pr)) => format!("PR #{}", pr.number),
            _ => String::new(),
        };
        Some(
            match crate::dispatch::pr::mergeable(&landed.lookup, record) {
                Ok(_) if self.dirty => {
                    format!("{number} open · commit or discard changes to merge")
                }
                Ok(_) => format!("{number} open"),
                Err(MergeRefusal::GhUnavailable(PrLookupError::Missing)) => return None,
                Err(MergeRefusal::GhUnavailable(error)) => error.message(),
                Err(MergeRefusal::NoPr) => "no pull request".into(),
                Err(MergeRefusal::NotOpen(crate::dispatch::pr::PrState::Merged))
                    if matches!(&landed.lookup, Ok(Some(pr))
                    if Some(&pr.base) != crate::dispatch::pr::record_base_branch(record).as_ref()) =>
                {
                    let into = match &landed.lookup {
                        Ok(Some(pr)) => pr.base.clone(),
                        _ => String::new(),
                    };
                    let base = crate::dispatch::pr::record_base_branch(record).unwrap_or_default();
                    format!("{number} merged into {into}, not {base}")
                }
                Err(MergeRefusal::NotOpen(state)) => format!("{number} {}", state.name()),
                Err(MergeRefusal::BaseMismatch { pr_base, base }) => {
                    format!("{number} targets {pr_base}, not {base}")
                }
            },
        )
    }

    /// The inspected record has no exact base ref, so no ancestry target is known and the
    /// branch stays whatever the refs say.
    pub fn no_recorded_base(&self) -> bool {
        self.inspected
            .as_ref()
            .is_some_and(|record| record.base_ref.is_none())
    }

    /// Copy a landed merged check onto the row. True when one landed.
    pub(super) fn apply_landed_check(&mut self) -> bool {
        let Some(verdict) = self.merge_check.as_ref().and_then(|check| check.take()) else {
            return false;
        };
        self.merge_check = None;
        self.check_failed = !verdict.confirmed;
        self.unreachable_remote = verdict.unreachable_remote;
        self.branch_merged = verdict.branch_merged;
        self.base_available = verdict.base_available;
        self.warning = verdict.warning;
        true
    }

    pub fn checking(&self) -> bool {
        self.merge_check.is_some()
    }

    /// No completed check vouches for the merged status: cleanup keeps the branch.
    pub fn merge_unconfirmed(&self) -> bool {
        self.checking() || self.check_failed
    }

    /// `y` deletes the branch: a completed check confirmed the merge into an available base,
    /// or GitHub merged the branch's exact tip (a squash or rebase).
    pub fn branch_deletable(&self) -> bool {
        !self.merge_unconfirmed()
            && self.unreachable_remote.is_none()
            && self.base_available
            && (self.branch_merged || self.pr_merged_at_tip())
    }

    /// The ref policy `y` cleans this row with: the card already refreshed the base off the
    /// event loop, so cleanup never fetches; an unfinished, failed or offline check keeps
    /// the branch.
    pub fn cleanup_refs(&self) -> crate::dispatch::CleanupRefs {
        if self.pr.merged.is_some() {
            // The base moved on GitHub after the card checked it: fetch it again.
            crate::dispatch::CleanupRefs::Fetch
        } else if self.merge_unconfirmed() {
            crate::dispatch::CleanupRefs::Unconfirmed
        } else if self.unreachable_remote.is_some() {
            crate::dispatch::CleanupRefs::Offline
        } else {
            crate::dispatch::CleanupRefs::Cached
        }
    }

    /// `y` cleans this dispatch. A dirty worktree is never removed, and the project's own folder
    /// loses nothing.
    pub fn cleanable(&self) -> bool {
        !self.dirty || self.in_folder
    }
}

/// The marked set behind a bulk cleanup card: every target completes in one save.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct BulkCleanup {
    /// The whole marked set, in mark order, including tasks without a live dispatch.
    pub targets: Vec<Uuid>,
    /// Board identifiers (`T12`) of targets with no live dispatch: marked done, nothing to clean.
    pub plain: Vec<String>,
    /// Targets whose recorded worktree was already gone, with the dispatch record inspected:
    /// on `y` or `n` they converge to cleaned only if that same record is still current and
    /// its worktree is still gone.
    pub missing: Vec<(Uuid, String, crate::domain::Dispatch)>,
    /// The `missing` targets whose agent pane (Herdr workspace) was still open: `y` and `m`
    /// close it.
    pub missing_panes: Vec<String>,
    /// Dispatched targets whose worktree could not be inspected, with the reason: kept, still
    /// marked done by `y` and `n`; `m` leaves them unchanged.
    pub refused: Vec<(Uuid, String, String)>,
}

/// Session-only start confirmation: the bulk card over a marked set where a start would
/// launch an agent, checked when `ctrl+s` opened it, or the relaunch card for one cursor task
/// whose agent is gone.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DispatchPrompt {
    /// The tasks `y` launches, in board order.
    pub launch: Vec<crate::dispatch::EligibleDispatch>,
    /// Marked tasks the card skips: the board identifier and the single-task refusal. They
    /// stay unstarted.
    pub skipped: Vec<(String, String)>,
    /// Marked tasks `y` only starts, in board order: unassigned, or already dispatched
    /// (relaunching stays cursor-only).
    pub start_only: Vec<(String, Uuid)>,
    /// Start-only rows that were done or archived when the card opened: the palette's absolute
    /// start corrects them to started. Only these may start while done or archived.
    pub corrections: Vec<Uuid>,
    /// Start-only rows assigned and never dispatched that cannot launch here, with why (not
    /// in Herdr, a desk task): `y` starts them plainly.
    pub no_launch: Vec<(Uuid, &'static str)>,
    /// Opened by the palette's absolute **set status: started** (any status but started
    /// moves) rather than `ctrl+s` (open and ready only); `y` rechecks the rows by it.
    pub any_status: bool,
    /// The relaunch card: one cursor task whose agent is gone. `y` relaunches it, `n` only
    /// starts it. `launch`, `skipped` and `start_only` are empty.
    pub relaunch: Option<RelaunchPrompt>,
    /// The start-anyway card: the start's targets still wait on tasks that are not done. `y`
    /// starts them anyway, through the same start route. Everything else is empty.
    pub start_anyway: Option<StartAnywayPrompt>,
    /// The git-repository check of the listed tasks, running off the event loop; rows show
    /// `checking…` until it lands.
    pub git_checks: Option<crate::dispatch::GitChecks>,
    /// First visible card row; the painter clamps it to the rows that fit.
    pub scroll: usize,
    /// The painter scrolls the `▸` option into view until a page key scrolls the card by hand.
    pub follow: bool,
    /// The `▸` cursor, the early-`Enter` guard and the double click.
    pub selector: OptionSelector<DispatchChoice>,
}

impl DispatchPrompt {
    pub fn checking(&self) -> bool {
        self.git_checks.is_some()
    }

    /// The relaunch card for one cursor task whose agent is gone.
    pub fn relaunch(prompt: RelaunchPrompt) -> Self {
        Self {
            launch: Vec::new(),
            skipped: Vec::new(),
            start_only: Vec::new(),
            corrections: Vec::new(),
            no_launch: Vec::new(),
            any_status: prompt.any_status,
            relaunch: Some(prompt),
            start_anyway: None,
            git_checks: None,
            scroll: 0,
            follow: true,
            selector: OptionSelector::default(),
        }
    }

    /// The start-anyway card over a start whose targets still wait.
    pub fn start_anyway(prompt: StartAnywayPrompt) -> Self {
        Self {
            launch: Vec::new(),
            skipped: Vec::new(),
            start_only: Vec::new(),
            corrections: Vec::new(),
            no_launch: Vec::new(),
            any_status: prompt.intent != crate::ui::input::BoardIntent::PrimaryVerb,
            relaunch: None,
            start_anyway: Some(prompt),
            git_checks: None,
            scroll: 0,
            follow: true,
            selector: OptionSelector::default(),
        }
    }
}

/// A start (`ctrl+s`, palette **set status: started**) whose targets still wait on tasks that
/// are not done, asking first. The marks stay, so `y` starts the same set.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct StartAnywayPrompt {
    /// One line per waiting target: `T203 runs after T202 (started)`.
    pub waiting: Vec<String>,
    /// The start that asked, replayed on `y`.
    pub intent: crate::ui::input::BoardIntent,
}

/// A cursor task whose dispatched agent is gone, asking before a relaunch.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RelaunchPrompt {
    pub task_id: Uuid,
    pub number: u64,
    /// The start's rule: any status but started moves (palette, reply box), or only open and
    /// ready (`ctrl+s`). `n` rechecks the task by it.
    pub any_status: bool,
    pub assignee: String,
    pub worktree: String,
    /// Where `y` relaunches it.
    pub env: crate::domain::TargetEnv,
}

/// Session-only cleanup confirmation: one row for the cursor task, or one per live dispatch
/// in a marked set.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CleanupPrompt {
    pub rows: Vec<CleanupRow>,
    /// `Some` for a marked set; `None` for the single cursor card.
    pub bulk: Option<BulkCleanup>,
    /// First visible card row; the painter clamps it to the rows that fit.
    pub scroll: usize,
    /// The painter scrolls the `▸` option into view: from the card opening, after an arrow
    /// and after a resize, until a page key scrolls the card by hand.
    pub follow: bool,
    /// `m`'s merges running off the event loop, with the task each job slot merges.
    pub merging: Option<(crate::dispatch::pr::MergeJob, Vec<Uuid>)>,
    /// Why `m` merged nothing before it started, such as an invalid `[merge]` setting.
    pub merge_note: Option<String>,
    /// `[merge] method`, for the `m` line's verb (`squash-merge PR #7`).
    pub method: crate::agents::MergeMethod,
    /// The `▸` cursor, the early-`Enter` guard and the double click.
    pub selector: OptionSelector<CleanupChoice>,
    /// `m` went nothing on: one line per task saying why it is unchanged. The card then only
    /// closes.
    pub settled: Option<Vec<(String, String)>>,
}

impl CleanupPrompt {
    pub fn single(row: CleanupRow) -> Self {
        Self::new(vec![row], None)
    }

    /// The card over a marked set.
    pub fn bulk(rows: Vec<CleanupRow>, bulk: BulkCleanup) -> Self {
        Self::new(rows, Some(bulk))
    }

    fn new(rows: Vec<CleanupRow>, bulk: Option<BulkCleanup>) -> Self {
        Self {
            rows,
            bulk,
            scroll: 0,
            follow: true,
            merging: None,
            merge_note: None,
            method: crate::agents::MergeMethod::default(),
            selector: OptionSelector::default(),
            settled: None,
        }
    }

    /// Whether `m` is offered: at least one listed PR can be merged.
    pub fn can_merge_any(&self) -> bool {
        self.merging.is_none() && self.rows.iter().any(CleanupRow::mergeable)
    }

    /// `m` is merging: the card waits for gh and takes no choice until it lands.
    pub fn merging(&self) -> bool {
        self.merging.is_some()
    }

    pub fn checking(&self) -> bool {
        self.rows.iter().any(CleanupRow::checking)
    }

    /// Whether `y` is offered: at least one listed worktree can be removed.
    pub fn can_clean_any(&self) -> bool {
        self.rows.iter().any(CleanupRow::cleanable)
    }
}

impl BoardModel {
    /// Open a cleanup card. The single card is cursor-only and clears marks; a bulk card keeps
    /// them, so `Esc` returns to the same marked set.
    pub fn begin_cleanup_prompt(&mut self, mut prompt: CleanupPrompt) {
        // The early-Enter guard counts from the card appearing, not from its inspection.
        prompt.selector.opened_at = Instant::now();
        if prompt.bulk.is_none() {
            self.clear_marks();
        }
        self.cleanup_max_scroll.set(usize::MAX);
        self.cleanup_layout.take();
        self.close_help();
        self.close_command_surface();
        self.ui.modal = Some(ActiveModal::Cleanup(prompt));
        self.clear_message();
    }

    pub fn cleanup_prompt(&self) -> Option<&CleanupPrompt> {
        match self.ui.modal.as_ref() {
            Some(ActiveModal::Cleanup(prompt)) => Some(prompt),
            _ => None,
        }
    }

    pub fn cleanup_prompt_mut(&mut self) -> Option<&mut CleanupPrompt> {
        match self.ui.modal.as_mut() {
            Some(ActiveModal::Cleanup(prompt)) => Some(prompt),
            _ => None,
        }
    }

    /// Whether this board shows the running cleanup's card.
    pub fn cleanup_card_open(&self) -> bool {
        matches!(self.ui.modal, Some(ActiveModal::Cleanup(_))) && self.cleanup_running()
    }

    /// Esc or `[x]` on the cleanup card. Before `y` it cancels (never while `m` merges); while
    /// the run works it hides
    /// the card (completion stays saved, cleanup continues, the status row reports it); once
    /// the run finished it closes with the summary.
    pub fn cancel_cleanup_card(&mut self) {
        // `m` is merging: the card stays until gh answers, so the merge lands on it.
        if self.cleanup_prompt().is_some_and(CleanupPrompt::merging) {
            return;
        }
        // A marked set's `m` that went on with nothing keeps the marks for a retry, and says
        // on the status row why nothing merged.
        let settled = self
            .cleanup_prompt()
            .filter(|prompt| prompt.bulk.is_some())
            .and_then(|prompt| prompt.settled.as_ref())
            .map(|settled| {
                std::iter::once("nothing merged · marks kept".to_string())
                    .chain(
                        settled
                            .iter()
                            .map(|(identifier, reason)| format!("{identifier} {reason}")),
                    )
                    .collect::<Vec<_>>()
                    .join(" · ")
            });
        let finished = self.cleanup_run().is_some_and(|run| run.finished());
        if let Some(summary) = settled {
            self.close_popup();
            self.post_cleanup_summary(summary, false);
        } else if !finished {
            self.close_popup();
        } else if let Some((summary, clean)) = self.finish_cleanup_run() {
            self.post_cleanup_summary(summary, clean);
        }
    }

    /// Open the bulk dispatch card. It keeps the marks, so `Esc` returns to the same set.
    pub fn begin_dispatch_prompt(&mut self, mut prompt: DispatchPrompt) {
        // The early-Enter guard counts from the card appearing.
        prompt.selector.opened_at = Instant::now();
        self.cleanup_max_scroll.set(usize::MAX);
        self.cleanup_layout.take();
        self.close_help();
        self.close_command_surface();
        self.ui.modal = Some(ActiveModal::Dispatch(prompt));
        self.clear_message();
    }

    pub fn dispatch_prompt(&self) -> Option<&DispatchPrompt> {
        match self.ui.modal.as_ref() {
            Some(ActiveModal::Dispatch(prompt)) => Some(prompt),
            _ => None,
        }
    }

    /// Close the card and take what it would launch.
    pub fn take_dispatch_prompt(&mut self) -> Option<DispatchPrompt> {
        let prompt = match self.ui.modal.take() {
            Some(ActiveModal::Dispatch(prompt)) => Some(prompt),
            other => {
                self.ui.modal = other;
                None
            }
        }?;
        self.clear_message();
        Some(prompt)
    }

    /// The block card while it owns input.
    pub fn block_card(&self) -> Option<&super::super::block::BlockCard> {
        match self.ui.modal.as_ref() {
            Some(ActiveModal::BlockCard(card)) => Some(card),
            _ => None,
        }
    }

    pub(in crate::ui::board) fn block_card_mut(
        &mut self,
    ) -> Option<&mut super::super::block::BlockCard> {
        match self.ui.modal.as_mut() {
            Some(ActiveModal::BlockCard(card)) => Some(card),
            _ => None,
        }
    }

    /// The task page's selected BLOCKED stop, if any. A selected step outranks it.
    pub fn block_target(&self) -> Option<super::super::block::BlockTarget> {
        super::super::block::selected_block_target(self)
    }

    /// The artifact selected on the task page, if any.
    pub fn selected_artifact(&self) -> Option<&crate::domain::Artifact> {
        let super::super::block::BlockTarget::Artifact(index) = self.block_target()? else {
            return None;
        };
        self.snapshot
            .task(self.page_task_id()?)?
            .artifacts
            .get(index)
    }

    /// Select the page's artifact at `index` (a click on its row). False when the page does
    /// not show it.
    pub fn select_artifact(&mut self, index: usize) -> bool {
        super::super::block::select_stop(self, super::super::block::BlockTarget::Artifact(index))
    }

    /// Whether the open task page shows any artifact (view mode, no edit session).
    pub fn page_shows_artifacts(&self) -> bool {
        super::super::block::page_ring_open(self)
            && self
                .page_task_id()
                .and_then(|id| self.snapshot.task(id))
                .is_some_and(|task| !task.artifacts.is_empty())
    }

    /// Whether `Enter` on the task page lands on a block option.
    pub fn block_option_selected(&self) -> bool {
        matches!(
            self.block_target(),
            Some(super::super::block::BlockTarget::Option(_))
        )
    }

    /// Whether `Enter` on the task page lands on the BLOCKED or REVIEW top line.
    pub fn block_heading_selected(&self) -> bool {
        self.block_target() == Some(super::super::block::BlockTarget::Heading)
    }

    /// Whether `Enter` on the task page lands on a review check.
    pub fn review_check_selected(&self) -> bool {
        matches!(
            self.block_target(),
            Some(super::super::block::BlockTarget::Check(_))
        )
    }

    /// Whether `Enter` on the task page lands on a closed record on the PAPER TRAIL.
    pub fn trail_record_selected(&self) -> bool {
        matches!(
            self.block_target(),
            Some(super::super::block::BlockTarget::Trail(_))
        )
    }

    /// Whether `Enter` on the task page lands on the PAPER TRAIL heading.
    pub fn trail_heading_selected(&self) -> bool {
        self.block_target() == Some(super::super::block::BlockTarget::TrailHeading)
    }

    /// Whether the task page shows its BLOCKED or REVIEW section (view mode, no edit session).
    pub fn page_section_open(&self) -> bool {
        super::super::block::page_section_open(self)
    }

    /// Whether the task page shows an open REVIEW section (view mode, no edit session).
    pub fn page_review_open(&self) -> bool {
        super::super::block::page_review_open(self)
    }

    /// The displayed task's open review round key and waiting-on target, if the task page
    /// currently shows one.
    pub fn page_review_snapshot(
        &self,
    ) -> Option<(Uuid, crate::domain::BlockKey, crate::domain::BlockOn)> {
        let id = self.page_task_id()?;
        let task = self.snapshot.task(id)?;
        let round = task.block.as_ref().filter(|block| block.is_review())?;
        Some((id, round.key(), round.on.clone()))
    }

    /// The task bound to the open task page, if any.
    pub fn page_task_id(&self) -> Option<Uuid> {
        self.form
            .as_ref()
            .filter(|form| form.is_task())
            .and_then(BoardForm::task_id)
    }

    /// Open the empty reply (feedback) box on the page's BLOCKED or REVIEW section.
    pub fn open_page_reply_box(&mut self) -> bool {
        super::super::block::begin_reply(self, "", None)
    }

    /// Whether `Enter` on the task page lands on the `N passed` line.
    pub fn passed_checks_selected(&self) -> bool {
        self.block_target() == Some(super::super::block::BlockTarget::PassedFold)
    }

    /// Whether the open reply box still answers the task's open record; otherwise it says so
    /// and keeps the draft.
    pub fn reply_box_current(&mut self, domain: &crate::domain::DomainState) -> bool {
        super::super::block::reply_box_current(domain, self)
    }

    /// Close the reply box without saving, back to the page or the board.
    pub fn close_reply_box(&mut self) {
        super::super::block::cancel_reply(self);
    }

    /// Whether the open reply box gives feedback on a review round.
    pub fn reply_is_feedback(&self) -> bool {
        super::super::block::active_reply(self).is_some_and(|(_, editor)| editor.review)
    }

    /// The task whose reply box is open, while it is open.
    pub fn reply_task_id(&self) -> Option<Uuid> {
        super::super::block::active_reply(self).map(|(id, _)| id)
    }

    /// The reply box's draft while it is open.
    pub fn reply_draft(&self) -> Option<&str> {
        super::super::block::active_reply(self).map(|(_, editor)| editor.buffer.value())
    }

    /// The task whose reply box is open inline under its board row.
    pub fn row_reply_task(&self) -> Option<Uuid> {
        self.ui.row_reply().map(|row| row.task)
    }

    /// The open decision card's cursor: the cleanup card before its run starts, else a start
    /// card. A running cleanup's card only reports, so it has none.
    pub(super) fn open_card_cursor(&mut self) -> Option<&mut dyn CardCursor> {
        let running = self.cleanup_running();
        match self.ui.modal.as_mut() {
            Some(ActiveModal::Cleanup(_)) if running => None,
            Some(ActiveModal::Cleanup(prompt)) => Some(prompt),
            Some(ActiveModal::Dispatch(prompt)) => Some(prompt),
            Some(ActiveModal::LaunchCard(prompt)) => Some(prompt),
            Some(ActiveModal::Sync(prompt)) => Some(prompt),
            _ => None,
        }
    }

    /// A decision card's `↑`/`↓`: move the option cursor (stopping at the ends) and scroll its
    /// line into view. A card without options (a run, a check still running) scrolls instead.
    pub fn step_cleanup_selection(&mut self, down: bool) {
        let layout = self.cleanup_layout.borrow().clone();
        let max_scroll = self.cleanup_max_scroll.get();
        let Some(card) = self.open_card_cursor() else {
            self.scroll_cleanup(down);
            return;
        };
        let Some(index) = card.step_option(down) else {
            self.scroll_cleanup(down);
            return;
        };
        let Some(&(start, end)) = layout.options.get(index) else {
            return;
        };
        let (scroll, follow) = card.scroll_follow();
        let shown = if *follow { layout.scroll } else { *scroll }.min(max_scroll);
        *follow = true;
        *scroll = if start < shown {
            start
        } else if layout.capacity > 0 && end > shown + layout.capacity {
            end.saturating_sub(layout.capacity)
        } else {
            shown
        };
    }

    /// Scroll the cleanup or start card one row; the painter records how far it may go.
    pub fn scroll_cleanup(&mut self, down: bool) {
        let horizon = self.cleanup_max_scroll.get();
        let painted = self.cleanup_layout.borrow().scroll;
        let running = self.cleanup_running();
        let (scroll, follow) = match self.ui.modal.as_mut() {
            Some(ActiveModal::Cleanup(prompt)) => (&mut prompt.scroll, &mut prompt.follow),
            Some(ActiveModal::Dispatch(prompt)) => (&mut prompt.scroll, &mut prompt.follow),
            Some(ActiveModal::LaunchCard(prompt)) => (&mut prompt.scroll, &mut prompt.follow),
            Some(ActiveModal::Sync(prompt)) => (&mut prompt.scroll, &mut prompt.follow),
            Some(ActiveModal::Typed(card)) => (&mut card.scroll, &mut false),
            _ => return,
        };
        // A page key takes over from the painter's scroll to the `▸` option.
        if std::mem::take(follow) && !running {
            *scroll = painted;
        }
        *scroll = if down {
            scroll.saturating_add(1).min(horizon)
        } else {
            scroll.saturating_sub(1)
        };
    }

    /// `Enter` on a card whose `▸` option a page key scrolled out of sight: scroll it back into
    /// view instead of running it, so nothing runs unseen. True when it did.
    pub fn reveal_hidden_cleanup_selection(&mut self) -> bool {
        let max_scroll = self.cleanup_max_scroll.get();
        let layout = self.cleanup_layout.borrow().clone();
        let Some(card) = self.open_card_cursor() else {
            return false;
        };
        let selected = card.selected_option();
        let (scroll, follow) = card.scroll_follow();
        if *follow || layout.capacity == 0 {
            return false;
        }
        let Some(&(start, end)) = selected.and_then(|index| layout.options.get(index)) else {
            return false;
        };
        let scroll = (*scroll).min(max_scroll);
        // In view: all of it, or its first rows when it is taller than the frame.
        let shown = start >= scroll
            && (end <= scroll + layout.capacity
                || (start == scroll && end - start > layout.capacity));
        if shown {
            return false;
        }
        *follow = true;
        true
    }

    /// The frame changed size: scroll the open card's `▸` option back into view, here and in
    /// the project preview.
    pub fn follow_cleanup_selection(&mut self) {
        match self.ui.modal.as_mut() {
            Some(ActiveModal::Cleanup(prompt)) => prompt.follow = true,
            Some(ActiveModal::Dispatch(prompt)) => prompt.follow = true,
            Some(ActiveModal::LaunchCard(prompt)) => prompt.follow = true,
            Some(ActiveModal::Sync(prompt)) => prompt.follow = true,
            _ => {}
        }
        if let Some(seat) = self.right_seat.as_deref_mut() {
            seat.follow_cleanup_selection();
        }
    }

    /// The open decision card's `Enter`, option click or choice key, resolved to the intent it
    /// runs through the shared selector; a key the card does not offer does nothing. `None`:
    /// nothing runs. Other intents (the launch card's own keys among them) pass through.
    pub fn resolve_card_choice(
        &mut self,
        intent: BoardIntent,
        now: Instant,
    ) -> Option<BoardIntent> {
        let cleanup_key = match intent {
            BoardIntent::ConfirmCleanup => Some(CleanupChoice::Clean),
            BoardIntent::KeepCleanup => Some(CleanupChoice::Keep),
            BoardIntent::MergeCleanup => Some(CleanupChoice::Merge),
            _ => None,
        };
        let dispatch_key = match intent {
            BoardIntent::ConfirmDispatch => Some(DispatchChoice::Launch),
            BoardIntent::StartWithoutRelaunch => Some(DispatchChoice::StartOnly),
            _ => None,
        };
        let selector = matches!(
            intent,
            BoardIntent::CleanupRunSelected | BoardIntent::CleanupClickOption(_)
        );
        let sync_key = match intent {
            BoardIntent::SyncKeepMine => Some(SyncChoice::KeepMine),
            BoardIntent::SyncKeepHome => Some(SyncChoice::KeepHome),
            _ => None,
        };
        if let (Some(_), Some(ActiveModal::Sync(prompt))) = (sync_key, self.ui.modal.as_mut()) {
            return prompt.resolve(intent, sync_key, now);
        }
        if !selector && cleanup_key.is_none() && dispatch_key.is_none() {
            return Some(intent);
        }
        // A confirmed cleanup's card only reports its run.
        if matches!(self.ui.modal, Some(ActiveModal::Cleanup(_))) && self.cleanup_running() {
            return None;
        }
        if intent == BoardIntent::CleanupRunSelected
            && self.reveal_ready(now)
            && self.reveal_hidden_cleanup_selection()
        {
            // The first `Enter` only shows what the second would run.
            return None;
        }
        // A key reaches only the card it belongs to.
        match self.ui.modal.as_mut() {
            Some(ActiveModal::Cleanup(prompt)) if dispatch_key.is_none() => {
                prompt.resolve(intent, cleanup_key, now)
            }
            Some(ActiveModal::Dispatch(prompt)) if cleanup_key.is_none() => {
                prompt.resolve(intent, dispatch_key, now)
            }
            Some(ActiveModal::LaunchCard(prompt)) if selector => prompt.resolve(intent, None, now),
            Some(ActiveModal::Sync(prompt)) if selector => prompt.resolve(intent, None, now),
            _ => None,
        }
    }

    /// Whether the open card's `Enter` would run something now (past the guard, an option).
    pub(super) fn reveal_ready(&self, now: Instant) -> bool {
        match self.ui.modal.as_ref() {
            Some(ActiveModal::Cleanup(prompt)) => {
                prompt.selector.enter(&prompt.options(), now).is_some()
            }
            Some(ActiveModal::Dispatch(prompt)) => {
                prompt.selector.enter(&prompt.options(), now).is_some()
            }
            Some(ActiveModal::LaunchCard(prompt)) => {
                prompt.selector.enter(&prompt.options(), now).is_some()
            }
            Some(ActiveModal::Sync(prompt)) => {
                prompt.selector.enter(&prompt.options(), now).is_some()
            }
            _ => false,
        }
    }

    /// Open the sync card on the change that Home did not take. False when there is none.
    pub fn open_sync_card(&mut self) -> bool {
        let Some(trouble) = self.chrome.sync_trouble.clone() else {
            return false;
        };
        self.cleanup_max_scroll.set(usize::MAX);
        self.cleanup_layout.take();
        self.close_help();
        self.close_command_surface();
        self.ui.modal = Some(ActiveModal::Sync(SyncPrompt::new(trouble)));
        self.clear_message();
        true
    }

    /// The sync card while it is up.
    pub fn sync_card(&self) -> Option<&SyncPrompt> {
        match self.ui.modal.as_ref() {
            Some(ActiveModal::Sync(prompt)) => Some(prompt),
            _ => None,
        }
    }

    /// Close the sync card, and give back what it showed.
    pub fn take_sync_card(&mut self) -> Option<SyncTrouble> {
        match self.ui.modal.take() {
            Some(ActiveModal::Sync(prompt)) => Some(prompt.trouble),
            other => {
                self.ui.modal = other;
                None
            }
        }
    }

    /// Keep `text`, which was typed on the board that closed here, on a card of its own. Nothing is
    /// shown where nothing was typed.
    pub fn keep_typed_text(&mut self, text: TypedText) {
        if text.is_empty() {
            return;
        }
        self.cleanup_max_scroll.set(usize::MAX);
        self.cleanup_layout.take();
        self.ui.modal = Some(ActiveModal::Typed(TypedCard { text, scroll: 0 }));
    }

    /// The card of what was typed on a board that closed, while it is up.
    pub fn typed_card(&self) -> Option<&TypedCard> {
        match self.ui.modal.as_ref() {
            Some(ActiveModal::Typed(card)) => Some(card),
            _ => None,
        }
    }

    /// Discard what was typed on a board that closed.
    pub fn discard_typed_text(&mut self) {
        if self.typed_card().is_some() {
            self.ui.modal = None;
            self.clear_message();
        }
    }

    /// Raise the two-choice launch card when the invocation project candidate is
    /// archived, at most once per session. Returns whether the card was raised.
    pub fn offer_launch_card(
        &mut self,
        state: &DomainState,
        snapshot: &InvocationSnapshot,
    ) -> bool {
        if self.launch_card_shown {
            return false;
        }
        let Some(path) = snapshot.this_repo.as_deref() else {
            return false;
        };
        if !state.is_project_archived(&path.to_string_lossy()) {
            return false;
        }
        self.launch_card_shown = true;
        let title = state
            .project_title(&path.to_string_lossy())
            .map(str::to_string);
        self.ui.modal = Some(ActiveModal::LaunchCard(
            super::super::launch_card::LaunchPrompt::new(path.to_path_buf(), title),
        ));
        true
    }

    /// The launch card while it is up.
    pub fn launch_card(&self) -> Option<&super::super::launch_card::LaunchPrompt> {
        match self.ui.modal.as_ref() {
            Some(ActiveModal::LaunchCard(prompt)) => Some(prompt),
            _ => None,
        }
    }

    pub(in crate::ui::board) fn take_launch_card(
        &mut self,
    ) -> Option<super::super::launch_card::LaunchPrompt> {
        match self.ui.modal.take() {
            Some(ActiveModal::LaunchCard(prompt)) => Some(prompt),
            other => {
                self.ui.modal = other;
                None
            }
        }
    }

    pub(in crate::ui::board) fn close_launch_card(&mut self) {
        if matches!(self.ui.modal, Some(ActiveModal::LaunchCard(_))) {
            self.ui.modal = None;
        }
    }
}
