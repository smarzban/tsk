use crate::dispatch::{self, CleanupError, DispatchHost, HostKind};
use crate::domain::{DomainError, DomainState, HumanStatus};
use crate::save_recovery::SaveRecovery;
use crate::store::TaskStore;
use crate::ui::board::{BoardModel, CleanupRowState, CleanupRun, CleanupRunRow};
use std::time::Instant;

use crate::app::bootstrap::record_notice_dismissals_without_blocking_persist;
use crate::app::cleanup::runs::poll_cleanup_runs;
use crate::app::cleanup::task_project;
use crate::app::dispatch_flow::{dispatch_unchanged, report_released, save_releasing};
use crate::app::persistence::{board_rejection_message, fail_board_save};

/// What a cleanup card's `y` or `n` did to the domain, before its one save.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CleanupConfirmed {
    /// `y`: the run that reports the card's rows. Its worker starts after the save, once
    /// every merged check landed ([`poll_cleanup_runs`]).
    pub run: Option<CleanupRun>,
    /// `n`: the status-row outcome.
    pub message: Option<String>,
    /// `y`: a marked set's tasks whose worktree was already gone and whose workspace is still
    /// open, identifier, dispatch, and task number. They close once the completion is saved.
    pub workspaces: Vec<(String, crate::domain::Dispatch, u64)>,
}

/// Apply a cleanup card's choice to the domain: complete the card's task, or the whole marked
/// set as one batch and one undo entry, and converge worktrees that were already gone. With
/// `y`, also plan each cleanable row for the worker. Completion never waits on a merged
/// check: it is saved at once, and the worker starts later ([`poll_cleanup_runs`]), so the
/// event loop never waits on a removal. A row kept here (uncommitted changes, changed since
/// the card opened) never stops the others.
pub fn confirm_cleanup_with_host(
    domain: &mut DomainState,
    model: &mut BoardModel,
    clean: bool,
    host_kind: HostKind,
    host: &mut impl DispatchHost,
) -> Result<Option<CleanupConfirmed>, DomainError> {
    let Some(prompt) = model.cleanup_prompt().cloned() else {
        return Ok(None);
    };
    let targets = match &prompt.bulk {
        // A target another actor removed since the card opened is dropped before any host
        // work, so a refused batch can never follow a cleanup.
        Some(bulk) => bulk
            .targets
            .iter()
            .copied()
            .filter(|id| domain.get(*id).is_some())
            .collect::<Vec<_>>(),
        None => match prompt.rows.first() {
            Some(row) => vec![row.task_id],
            None => return Ok(None),
        },
    };
    // A marked set's `y` leaves uncommitted work exactly as it was: not even done.
    let unchanged = prompt
        .rows
        .iter()
        .filter(|row| clean && prompt.bulk.is_some() && !row.cleanable())
        .filter(|row| targets.contains(&row.task_id))
        .map(|row| {
            (
                row.task_id,
                format!("T{}", row.number),
                row.unchanged_reason(),
            )
        })
        .collect::<Vec<_>>();
    let targets = targets
        .into_iter()
        .filter(|id| !unchanged.iter().any(|(dirty, ..)| dirty == id))
        .collect::<Vec<_>>();
    if targets.is_empty() {
        return Ok(None);
    }
    let mut plan = Vec::new();
    let mut waiting = Vec::new();
    let mut rows = Vec::new();
    for row in prompt
        .rows
        .iter()
        .filter(|row| clean && targets.contains(&row.task_id))
    {
        let kept = |error: CleanupError| CleanupRowState::kept(&error);
        let state = if !row.cleanable() {
            Some(kept(CleanupError::DirtyWorktree))
        } else if !dispatch_unchanged(domain, row.task_id, row.inspected.as_ref()) {
            Some(kept(CleanupError::DispatchChanged))
        } else {
            // The refs are settled when the worker starts, from this row's merged check.
            match dispatch::cleanup_plan(domain, row.task_id, dispatch::CleanupRefs::Unconfirmed) {
                Ok(planned) => {
                    plan.push(planned);
                    waiting.push(row.clone());
                    None
                }
                Err(error) => Some(kept(error)),
            }
        };
        let state = state.unwrap_or(if row.checking() {
            CleanupRowState::Checking
        } else {
            CleanupRowState::Queued
        });
        rows.push(CleanupRunRow {
            task_id: row.task_id,
            number: row.number,
            slot: matches!(state, CleanupRowState::Checking | CleanupRowState::Queued)
                .then(|| plan.len() - 1),
            inspected: row.inspected.clone(),
            state,
        });
    }
    let mut missing = 0;
    let mut workspaces = Vec::new();
    if let Some(bulk) = &prompt.bulk {
        for (id, identifier, inspected) in &bulk.missing {
            // The card's snapshot may be stale: another board can have relaunched this task
            // since. Converge only the dispatch that was inspected, and only while its
            // worktree is still gone; a relaunched or reappeared worktree is left live.
            let same_dispatch = domain
                .get(*id)
                .and_then(|task| task.dispatch.as_ref())
                .is_some_and(|record| record == inspected);
            let still_missing = if same_dispatch {
                dispatch::inspect_cleanup_cached_with_host(domain, *id, host_kind, host)
                    .ok()
                    .filter(|preview| !preview.inspection.worktree_exists)
            } else {
                None
            };
            if let Some(preview) = still_missing {
                domain.record_dispatch_cleaned(*id, crate::domain::CleanupOutcome::Missing)?;
                missing += 1;
                // `n` keeps what the dispatch left, its workspace included.
                if clean
                    && host_kind.for_record(&preview.record).is_hosted()
                    && preview.inspection.workspace_exists
                {
                    workspaces.push((identifier.clone(), preview.record, preview.number));
                }
            }
        }
    }
    let done = targets
        .iter()
        .filter(|id| {
            domain
                .get(**id)
                .is_some_and(|task| task.status != HumanStatus::Done)
        })
        .count();
    if prompt.bulk.is_some() {
        domain.complete_batch_after_cleanup(&targets)?;
        model.clear_marks();
    } else {
        domain.complete_after_cleanup(targets[0])?;
    }
    if !clean {
        model.close_popup();
        let message = match prompt.bulk {
            Some(_) if missing > 0 => {
                format!("done {done} · worktrees kept · {missing} already gone")
            }
            Some(_) => format!("done {done} · worktrees kept"),
            None => format!(
                "done T{} · worktree kept",
                prompt.rows.first().map_or(0, |row| row.number)
            ),
        };
        return Ok(Some(CleanupConfirmed {
            run: None,
            message: Some(message),
            workspaces,
        }));
    }
    // The run owns the merged checks from here: the card's copies stop competing for them.
    if let Some(prompt) = model.cleanup_prompt_mut() {
        for row in &mut prompt.rows {
            row.merge_check = None;
        }
    }
    let refused = prompt
        .bulk
        .as_ref()
        .map(|bulk| {
            bulk.refused
                .iter()
                .map(|(_, identifier, reason)| (identifier.clone(), reason.clone()))
                .collect()
        })
        .unwrap_or_default();
    let run = CleanupRun {
        job: dispatch::CleanupJob::new(plan.len()),
        rows,
        bulk: prompt.bulk.as_ref().map(|_| (done, missing)),
        refused,
        settled: false,
        waiting,
        plan,
        start_deadline: Instant::now() + dispatch::MERGE_CHECK_TIMEOUT,
        started: false,
        merged: Vec::new(),
        unmerged: unchanged
            .into_iter()
            .map(|(_, identifier, reason)| (identifier, reason))
            .collect(),
        workspaces: Vec::new(),
        closing: None,
    };
    Ok(Some(CleanupConfirmed {
        run: Some(run),
        message: None,
        workspaces,
    }))
}

/// A cleanup card's choice: `y` (clean) or `n`, and what an `m` merged first.
pub(in crate::app) struct CleanupChoice {
    pub(in crate::app) clean: bool,
    pub(in crate::app) merges: MergeReport,
}

/// What a cleanup card's `m` did, for the run's card and status-row summary.
#[derive(Default)]
pub(in crate::app) struct MergeReport {
    pub(in crate::app) merged: Vec<crate::ui::board::MergedPr>,
    pub(in crate::app) unmerged: Vec<(String, String)>,
}

/// Apply a cleanup card's choice and make the completion durable before any worktree is
/// touched; with `y`, start the run that reports the card's rows.
#[allow(clippy::too_many_arguments)]
pub(in crate::app) fn confirm_cleanup_and_save(
    store: &TaskStore,
    domain: &mut DomainState,
    model: &mut BoardModel,
    save_recovery: &mut SaveRecovery<DomainState>,
    baseline: DomainState,
    choice: CleanupChoice,
    host_kind: HostKind,
    host: &mut impl DispatchHost,
    name_agent: &mut dyn FnMut(dispatch::AgentNaming),
) {
    let confirmed = match confirm_cleanup_with_host(domain, model, choice.clean, host_kind, host) {
        Ok(confirmed) => confirmed,
        Err(error) => {
            model.close_popup();
            model.set_message(board_rejection_message(&error));
            return;
        }
    };
    let dispatches = model.bulk_dispatch_slot();
    // Completion is durable before any worktree is touched.
    let released = match save_releasing(store, domain, &dispatches, host_kind, host) {
        Ok(released) => released,
        Err(error) => {
            model.close_popup();
            fail_board_save(domain, model, save_recovery, baseline, error.to_string());
            return;
        }
    };
    model.sync_from_domain(domain);
    // The cleanup card owns the status row: its summary carries what started.
    model.released_note = report_released(&released, name_agent);
    match confirmed {
        Some(CleanupConfirmed {
            run: Some(mut run),
            workspaces,
            ..
        }) => {
            if !workspaces.is_empty() {
                let split = |(identifier, record, number)| (identifier, (record, number));
                let (identifiers, workspaces) = workspaces.into_iter().map(split).unzip();
                run.closing = Some((identifiers, host.begin_workspace_closes(workspaces)));
            }
            run.merged = choice.merges.merged;
            run.unmerged.splice(0..0, choice.merges.unmerged);
            model.begin_cleanup_run(run);
            poll_cleanup_runs(store, domain, model, save_recovery, host_kind, host);
        }
        // Worktrees kept on purpose are still kept: the outcome stays until the next action.
        Some(CleanupConfirmed {
            message: Some(message),
            ..
        }) => model.post_cleanup_summary(message, false),
        _ => {}
    }
    record_notice_dismissals_without_blocking_persist(store, domain);
}

/// Cleanup card `m`: merge each listed open pull request with gh, off the event loop. Nothing
/// about the tasks changes until the merges land ([`land_cleanup_merges_with_host`]); an
/// invalid `[merge]` setting merges nothing and says why on the card.
pub(in crate::app) fn begin_cleanup_merges(
    store: &TaskStore,
    domain: &DomainState,
    model: &mut BoardModel,
    host: &mut impl DispatchHost,
) {
    let Some(prompt) = model.cleanup_prompt_mut() else {
        return;
    };
    if !prompt.can_merge_any() {
        return;
    }
    let method = match crate::agents::MergeMethod::load(store.path()) {
        Ok(method) => method,
        Err(error) => {
            prompt.merge_note = Some(error.to_string());
            return;
        }
    };
    prompt.merge_note = None;
    let mut rows = Vec::new();
    for row in prompt.rows.iter_mut().filter(|row| row.mergeable()) {
        row.pr.merge_failed = None;
        let project = task_project(domain, row.task_id);
        match (project, &row.inspected) {
            (Some(project), Some(record))
                if dispatch_unchanged(domain, row.task_id, Some(record)) =>
            {
                rows.push(dispatch::MergeRow {
                    task_id: row.task_id,
                    number: row.number,
                    project,
                    record: record.clone(),
                });
            }
            _ => row.pr.merge_failed = Some(CleanupError::DispatchChanged.reason()),
        }
    }
    if rows.is_empty() {
        return;
    }
    let job = dispatch::pr::MergeJob::new(rows.len());
    prompt.merging = Some((job.clone(), rows.iter().map(|row| row.task_id).collect()));
    host.begin_merges(job, rows, method);
}

/// Land a cleanup card's `m` once every merge answered, on this board and its project preview.
/// Merged rows, and on a marked set every other task but uncommitted work or one that could
/// not be inspected, go on exactly as `y` (done in one save, one undo entry, then cleanup); a
/// row whose merge failed stays as it was, its card line saying why. Nothing went on: the card
/// stays open with each reason.
pub(in crate::app) fn land_cleanup_merges_with_host(
    store: &TaskStore,
    domain: &mut DomainState,
    model: &mut BoardModel,
    save_recovery: &mut SaveRecovery<DomainState>,
    host_kind: HostKind,
    host: &mut impl DispatchHost,
    name_agent: &mut dyn FnMut(dispatch::AgentNaming),
) {
    if save_recovery.is_pending() {
        return;
    }
    land_cleanup_merges_on(
        store,
        domain,
        model,
        save_recovery,
        host_kind,
        host,
        name_agent,
    );
    if let Some(seat) = model.preview_seat_mut() {
        land_cleanup_merges_on(
            store,
            domain,
            seat,
            save_recovery,
            host_kind,
            host,
            name_agent,
        );
    }
}

#[allow(clippy::too_many_arguments)]
fn land_cleanup_merges_on(
    store: &TaskStore,
    domain: &mut DomainState,
    board: &mut BoardModel,
    save_recovery: &mut SaveRecovery<DomainState>,
    host_kind: HostKind,
    host: &mut impl DispatchHost,
    name_agent: &mut dyn FnMut(dispatch::AgentNaming),
) {
    let Some(prompt) = board.cleanup_prompt_mut() else {
        return;
    };
    let Some(results) = prompt.merging.as_ref().and_then(|(job, _)| job.results()) else {
        return;
    };
    let (_, ids) = prompt.merging.take().expect("merging");
    let mut report = MergeReport::default();
    let mut merged = Vec::new();
    for (id, result) in ids.iter().zip(results) {
        let Some(row) = prompt.rows.iter_mut().find(|row| row.task_id == *id) else {
            continue;
        };
        let identifier = format!("T{}", row.number);
        match result {
            Ok(outcome) => {
                report.merged.push(crate::ui::board::MergedPr {
                    identifier,
                    pr: format!("PR #{} ({})", outcome.pr.number, outcome.method.name()),
                    remote_left: outcome.remote_branch_left,
                });
                // The run fetches the base itself; the card's pre-merge check is moot.
                row.merge_check = None;
                row.pr.merged = Some(outcome);
                merged.push(*id);
            }
            Err(error) => {
                let reason = match &error {
                    dispatch::pr::MergeError::NotMergedYet(_) => {
                        let number = row
                            .pr_number()
                            .map_or(String::new(), |number| format!(" #{number}"));
                        format!("PR{number} is queued, not merged yet")
                    }
                    _ => format!("merge failed: {}", error.message()),
                };
                row.pr.merge_failed = Some(error.message());
                report.unmerged.push((identifier, reason));
            }
        }
    }
    // Everything else on the card goes on with the ones `m` just merged, exactly as `y`: done,
    // and tidied as far as is safe (a branch nothing confirms merged is kept). Targets without
    // a row go on too (no dispatch: done; worktree already gone: converged). Only uncommitted
    // work, a failed merge and a task that could not be inspected stay exactly as they were,
    // and the card names each and why.
    let mut dropped = Vec::new();
    for row in &prompt.rows {
        let failed = !merged.contains(&row.task_id)
            && (ids.contains(&row.task_id) || row.pr.merge_failed.is_some());
        if !row.cleanable() || failed {
            dropped.push(row.task_id);
            if !ids.contains(&row.task_id) {
                report
                    .unmerged
                    .push((format!("T{}", row.number), row.unchanged_reason()));
            }
        }
    }
    let going = match prompt.bulk.as_ref() {
        Some(bulk) => {
            for (id, identifier, reason) in &bulk.refused {
                dropped.push(*id);
                report
                    .unmerged
                    .push((identifier.clone(), format!("can't inspect: {reason}")));
            }
            bulk.targets.iter().any(|id| !dropped.contains(id))
        }
        None => prompt
            .rows
            .iter()
            .any(|row| !dropped.contains(&row.task_id)),
    };
    if !going {
        // Nothing went on: the card says why for each task, and only closes.
        prompt.settled = Some(report.unmerged);
        return;
    }
    prompt.rows.retain(|row| !dropped.contains(&row.task_id));
    if let Some(bulk) = prompt.bulk.as_mut() {
        bulk.targets.retain(|id| !dropped.contains(id));
        bulk.refused.clear();
    }
    let baseline = domain.clone();
    confirm_cleanup_and_save(
        store,
        domain,
        board,
        save_recovery,
        baseline,
        CleanupChoice {
            clean: true,
            merges: report,
        },
        host_kind,
        host,
        name_agent,
    );
}
