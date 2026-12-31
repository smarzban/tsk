use crate::agents::{AgentProfiles, ConfigDocument};
use crate::dispatch::{self, DispatchError, DispatchHost, HostKind};
use crate::domain::{DomainState, HumanStatus};
use crate::placement::LOCAL;
use crate::save_recovery::SaveRecovery;
use crate::store::TaskStore;
use crate::ui::board::BoardModel;
use std::io;

use crate::app::bootstrap::record_notice_dismissals_without_blocking_persist;
use crate::app::cleanup::{plural, CLEANUP_BUSY};
use crate::app::dispatch_flow::start::{
    start_launches, start_moves, start_no_launch, START_TARGET_CHANGED,
};
use crate::app::dispatch_flow::{
    dispatch_running, land_released_run, run_board_dispatch, start_plain_and_save,
};

pub(in crate::app) const BULK_DISPATCH_RUNNING: &str = "a bulk dispatch is still running";

/// [`BULK_DISPATCH_RUNNING`] for one cursor task's launch, or a completion's released ones.
pub(in crate::app) const DISPATCH_RUNNING: &str = "a dispatch is still running";

/// Quit waits while a reply or closing message is still on its way to an agent.
pub(in crate::app) const REPLY_RUNNING: &str = "a reply is still being sent";
pub(in crate::app) const CLOSE_RUNNING: &str = "a workspace is still being closed";

/// Why a marked task is skipped: the single-task refusal, in the card's short words.
fn bulk_dispatch_skip_reason(error: &DispatchError) -> String {
    match error {
        DispatchError::NoAssignee => "unassigned".into(),
        DispatchError::AssigneeNotAgent { name, .. } if name == crate::domain::OWNER => {
            "assigned to you".into()
        }
        DispatchError::AssigneeNotAgent { name, .. } => format!("assigned to @{name} (person)"),
        DispatchError::AlreadyDispatched(_) => "already dispatched (use dispatch again)".into(),
        DispatchError::NeedsGitProject => "not a project in a git repo".into(),
        DispatchError::DoneTask => "done".into(),
        DispatchError::ArchivedTask => "archived".into(),
        DispatchError::SoftDeletedTask => "deleted".into(),
        // One question at a time: a set asks none.
        DispatchError::AmbiguousEnvironment(_) => "on several machines (e chooses one)".into(),
        error => error.to_string(),
    }
}

/// Check every marked task with the single-task rules from task state alone (the git check runs
/// off the event loop), then return the ones that pass, in board order, and the skipped ones
/// with their reason.
pub(in crate::app) fn check_marked_dispatches(
    domain: &DomainState,
    ids: impl IntoIterator<Item = uuid::Uuid>,
    profiles: &AgentProfiles,
    host_kind: HostKind,
) -> (Vec<dispatch::EligibleDispatch>, Vec<(String, String)>) {
    let mut ids = ids.into_iter().collect::<Vec<_>>();
    ids.sort_by_key(|id| domain.get(*id).and_then(|task| task.number));
    let mut launch = Vec::new();
    let mut skipped = Vec::new();
    for id in ids {
        let reason = match dispatch::check_task(domain, id, profiles, host_kind) {
            Ok(eligible) => {
                launch.push(eligible);
                continue;
            }
            Err(error) => bulk_dispatch_skip_reason(&error),
        };
        let identifier = domain
            .get(id)
            .and_then(|task| task.board_identifier())
            .unwrap_or_else(|| "task".to_string());
        skipped.push((identifier, reason));
    }
    (launch, skipped)
}

/// `ctrl+s` on a marked set where a start would launch: one card listing what `y` launches,
/// what it only starts, and what stays unstarted with the reason. It opens at once; the
/// git-repository check runs off the event loop and its rows show `checking…` until it lands.
/// Nothing changes and the marks stay until `y`. With nothing to launch or start there is no
/// card, only the refusal. Returns `true` (the start was handled here).
#[allow(clippy::too_many_arguments)]
pub(in crate::app) fn open_bulk_start_card(
    domain: &DomainState,
    model: &mut BoardModel,
    store: &TaskStore,
    targets: &[uuid::Uuid],
    any_status: bool,
    host_kind: HostKind,
    host: &mut impl DispatchHost,
) -> bool {
    if model.bulk_dispatch_running() {
        model.set_message(format!(
            "{} · wait for it to finish",
            dispatch_running(model)
        ));
        return true;
    }
    if model.cleanup_running() {
        model.set_message(CLEANUP_BUSY);
        return true;
    }
    // The palette's absolute start corrects done and archived tasks to started, as its plain
    // batch does: they are start-only rows, never launches. `ctrl+s` leaves them out.
    let mut starting = targets
        .iter()
        .filter_map(|id| domain.get(*id))
        .filter(|task| {
            start_moves(task, any_status)
                && (any_status || (task.status != HumanStatus::Done && !task.archived))
        })
        .collect::<Vec<_>>();
    starting.sort_by_key(|task| task.number);
    let corrections = starting
        .iter()
        .filter(|task| task.status == HumanStatus::Done || task.archived)
        .map(|task| task.id)
        .collect::<Vec<_>>();
    let (launching, start_only): (Vec<_>, Vec<_>) = starting
        .into_iter()
        .partition(|task| start_launches(domain, task, host_kind));
    let no_launch = start_only
        .iter()
        .filter_map(|task| start_no_launch(domain, task, host_kind).map(|reason| (task.id, reason)))
        .collect::<Vec<_>>();
    let start_only = start_only
        .into_iter()
        .map(|task| {
            (
                task.board_identifier()
                    .unwrap_or_else(|| "task".to_string()),
                task.id,
            )
        })
        .collect::<Vec<_>>();
    let launching = launching.iter().map(|task| task.id).collect::<Vec<_>>();
    if let Err(error) = dispatch::ensure_platform_supported() {
        model.set_message(error.to_string());
        return true;
    }
    let profiles = match AgentProfiles::load(store.path()) {
        Ok(profiles) => profiles,
        Err(error) => {
            model.set_message(error.to_string());
            return true;
        }
    };
    open_bulk_dispatch_card(
        domain,
        model,
        launching,
        start_only,
        corrections,
        no_launch,
        any_status,
        &profiles,
        host_kind,
        host,
    );
    true
}

/// The bulk start card over `launching` (assigned, never dispatched) and `start_only`.
#[allow(clippy::too_many_arguments)]
pub fn open_bulk_dispatch_card(
    domain: &DomainState,
    model: &mut BoardModel,
    launching: Vec<uuid::Uuid>,
    start_only: Vec<(String, uuid::Uuid)>,
    corrections: Vec<uuid::Uuid>,
    no_launch: Vec<(uuid::Uuid, &'static str)>,
    any_status: bool,
    profiles: &AgentProfiles,
    host_kind: HostKind,
    host: &mut impl DispatchHost,
) {
    let (launch, skipped) = check_marked_dispatches(domain, launching, profiles, host_kind);
    if launch.is_empty() && start_only.is_empty() {
        model.set_message(crate::ui::board::nothing_to_dispatch(&skipped));
        return;
    }
    // One on another machine is that machine's to check.
    let mut projects = launch
        .iter()
        .filter(|eligible| eligible.env().is_none())
        .map(|eligible| eligible.project().to_path_buf())
        .collect::<Vec<_>>();
    projects.sort();
    projects.dedup();
    let git_checks = (!projects.is_empty()).then(|| host.begin_git_checks(projects));
    model.begin_dispatch_prompt(crate::ui::board::DispatchPrompt {
        launch,
        skipped,
        start_only,
        corrections,
        no_launch,
        any_status,
        relaunch: None,
        start_anyway: None,
        git_checks,
        scroll: 0,
        follow: true,
        selector: Default::default(),
    });
    // A host that checked inline has its answer now.
    model.poll_dispatch_checks();
}

/// `y` on the start card. The relaunch card relaunches its one task. The bulk card starts its
/// start-only rows in one save, then rechecks each listed launch against the refreshed board
/// (another board or the CLI may have dispatched or changed it, or sent it to another machine
/// than the card names), clears the marks, and starts
/// the launches through the host. Each launch confirms its repository before creating
/// anything. Outcomes are recorded as they land ([`land_bulk_dispatch_with_host`]).
#[allow(clippy::too_many_arguments)]
pub(in crate::app) fn start_bulk_dispatch(
    store: &TaskStore,
    domain: &mut DomainState,
    model: &mut BoardModel,
    save_recovery: &mut SaveRecovery<DomainState>,
    baseline: DomainState,
    host_kind: HostKind,
    host: &mut impl DispatchHost,
    name_agent: &mut dyn FnMut(dispatch::AgentNaming),
) -> io::Result<()> {
    let Some(prompt) = model.take_dispatch_prompt() else {
        return Ok(());
    };
    if let Some(relaunch) = prompt.relaunch {
        let task = domain.get(relaunch.task_id);
        if task.is_some_and(|task| domain.resolve_target_env(task) != relaunch.env) {
            model.clear_marks();
            model.set_message(START_TARGET_CHANGED);
            return Ok(());
        }
        run_board_dispatch(
            store,
            domain,
            model,
            save_recovery,
            Some(relaunch.task_id),
            true,
            host_kind,
            host,
            name_agent,
        );
        return Ok(());
    }
    let mut start_refused = Vec::new();
    // What the start-only rows sent their running agents, said after the launches report.
    let mut delivered = None;
    if !prompt.start_only.is_empty() {
        let ids = prompt
            .start_only
            .iter()
            .map(|(_, id)| *id)
            .collect::<Vec<_>>();
        model.clear_marks();
        let before = domain.clone();
        let Some(started) = start_plain_and_save(
            store,
            domain,
            model,
            save_recovery,
            baseline,
            &ids,
            &prompt.corrections,
            prompt.any_status,
            true,
            host_kind,
            host,
        ) else {
            return Ok(());
        };
        let refused = &started.refused;
        if prompt.launch.is_empty() {
            let moved = ids
                .iter()
                .filter(|id| {
                    domain.get(**id).map(|task| task.status)
                        != before.get(**id).map(|task| task.status)
                })
                .count();
            let mut message = format!("started {}", plural(moved, "task"));
            if !refused.is_empty() {
                message.push_str(&format!(
                    " · not started: {} assigned since the card opened",
                    refused.join(", ")
                ));
            }
            model.set_message(started.with_delivery(message));
            return Ok(());
        }
        start_refused = started.refused.clone();
        delivered = started.delivered;
    }
    let document = ConfigDocument::read(store.path());
    let profiles = match document.agent_profiles() {
        Ok(profiles) => profiles,
        Err(error) => {
            model.set_message(error.to_string());
            return Ok(());
        }
    };
    let dispatch_settings = document.dispatch_settings().ok();
    let total = prompt.launch.len();
    let (mut jobs, mut failed) = check_marked_dispatches(
        domain,
        prompt.launch.iter().map(|eligible| eligible.id),
        &profiles,
        host_kind,
    );
    if let Some(dispatch_settings) = dispatch_settings {
        for job in &mut jobs {
            *job = job
                .clone()
                .with_dispatch_settings(dispatch_settings.clone());
        }
    }
    // Nobody said yes to a launch on another machine than the one the card named.
    jobs.retain(|job| {
        let listed = prompt.launch.iter().find(|listed| listed.id == job.id);
        let stays = listed.is_some_and(|listed| listed.env() == job.env());
        if !stays {
            let on = job.env().map_or(LOCAL, |env| domain.environment_name(env));
            let reason = format!("moved to {on} since the card opened");
            failed.push((format!("T{}", job.number), reason));
        }
        stays
    });
    model.clear_marks();
    if jobs.is_empty() {
        model.set_message(crate::ui::board::nothing_to_dispatch(&failed));
        return Ok(());
    }
    let mut run = crate::ui::board::BulkDispatchRun::new(host.begin_launches(jobs), total);
    run.failed = failed;
    run.failed.extend(
        start_refused
            .into_iter()
            .map(|identifier| (identifier, "assigned since the card opened".to_string())),
    );
    model.set_message(run.message());
    model.begin_bulk_dispatch(run);
    // A host that launched inline has every outcome ready now.
    land_bulk_dispatch_with_host(store, domain, model, save_recovery, name_agent)?;
    if let Some(line) = delivered {
        let message = model.message().map(str::to_string);
        model.set_message(match message {
            Some(message) => format!("{message} · {line}"),
            None => line,
        });
    }
    Ok(())
}

/// A launch whose record is durable: count it and name its agent.
fn settle_saved_launch(
    run: &mut crate::ui::board::BulkDispatchRun,
    pending: crate::ui::board::PendingLaunch,
    name_agent: &mut dyn FnMut(dispatch::AgentNaming),
) {
    pending.claim.recorded();
    if let Some(kept) = pending.kept_status {
        run.kept_status.push((pending.identifier.clone(), kept));
    }
    run.launched.push((pending.identifier, pending.assignee));
    if let Some(naming) = pending.naming {
        name_agent(naming);
    }
}

/// Record one landed launch on `domain`, by the rule every launch follows
/// ([`dispatch::record_launch`]), and note on `run` how it went. Its save is still to come.
fn record_landed(
    domain: &mut DomainState,
    run: &mut crate::ui::board::BulkDispatchRun,
    job: dispatch::EligibleDispatch,
    launch: dispatch::Launched,
) {
    let identifier = format!("T{}", job.number);
    let task_id = job.id;
    run.warnings.extend(launch.warning.clone());
    let result = match dispatch::record_launch(domain, job, launch, true) {
        Ok(result) => result,
        Err((launch, reason)) => {
            launch.claim.clear();
            let worktree = launch.record.worktree;
            run.failed
                .push((identifier, format!("launched in {worktree}, but {reason}")));
            return;
        }
    };
    // The cursor task's start is undoable, in the same save as its record.
    let moved_from = run.single.as_ref().and_then(|single| single.previous);
    if let Some(previous) = moved_from.filter(|_| result.kept.is_none()) {
        if let Err(error) = domain.push_start_undo(task_id, previous) {
            run.warnings.push(error.to_string());
        }
    }
    run.pending.push(crate::ui::board::PendingLaunch {
        task_id,
        identifier,
        assignee: result.assignee,
        record: result.record,
        naming: result.naming,
        kept_status: result.kept.map(|kept| kept.word().to_string()),
        claim: result.claim,
    });
}

/// A launch on another machine that fails uses up the owner's approval, and its worker takes that off
/// the task in the store. Show it now, so that whoever sits here is offered to approve another one.
/// A store that cannot be read says so at the next look.
pub(in crate::app) fn see_what_failing_changed(
    store: &TaskStore,
    domain: &mut DomainState,
    model: &mut BoardModel,
) {
    if let Ok(saved) = store.load() {
        domain.merge_tasks_from_disk(&saved);
        model.sync_from_domain(domain);
    }
}

/// Record the bulk launches that landed, one save per poll, like a single dispatch: the record
/// and `started`. Polled every board-loop iteration, wherever the batch was started: the outer
/// board and its project preview share it, so navigation never drops it.
///
/// - A launch whose task vanished or was dispatched elsewhere meanwhile is reported, never
///   recorded over. A task whose status the human changed after `y` (or archived or deleted)
///   gets its record but keeps that status, and the outcome says so.
/// - Outcomes stay on the batch while a save failure is unresolved. A failed read or save goes
///   to save recovery holding the recorded launches; a later poll settles them: kept if Retry
///   saved them, reported as launched but not recorded (with the workspace whose agent is
///   running) if Cancel discarded them. Agents are named only once their record is saved.
pub fn land_bulk_dispatch_with_host(
    store: &TaskStore,
    domain: &mut DomainState,
    model: &mut BoardModel,
    save_recovery: &mut SaveRecovery<DomainState>,
    name_agent: &mut dyn FnMut(dispatch::AgentNaming),
) -> io::Result<()> {
    if save_recovery.is_pending() {
        return Ok(());
    }
    let Some(mut run) = model.take_bulk_dispatch() else {
        return Ok(());
    };
    if !run.released.is_empty() {
        land_released_run(store, domain, model, run, name_agent);
        return Ok(());
    }
    let before = run.message();
    // A failed save left these recorded; recovery has resolved it since.
    for pending in std::mem::take(&mut run.pending) {
        let saved = domain
            .get(pending.task_id)
            .and_then(|task| task.dispatch.as_ref())
            == Some(&pending.record);
        if saved {
            settle_saved_launch(&mut run, pending, name_agent);
        } else {
            run.unrecorded
                .push((pending.identifier, pending.record.session));
        }
    }
    let mut launched = Vec::new();
    let failed_before = run.failed.len();
    for (job, outcome) in run.batch.take_landed() {
        match outcome {
            Ok(launch) => launched.push((job, launch)),
            Err(error) => {
                let reason = match &error {
                    // Its own text names the CLI's flag.
                    DispatchError::AlreadyDispatched(_) => bulk_dispatch_skip_reason(&error),
                    error => error.to_string(),
                };
                run.failed.push((format!("T{}", job.number), reason));
            }
        }
    }
    if run.failed.len() > failed_before {
        see_what_failing_changed(store, domain, model);
    }
    if !launched.is_empty() {
        let mut baseline = domain.clone();
        let ((), saved) = dispatch::save_recording(store, domain, launched, |domain, launched| {
            for (job, launch) in launched {
                record_landed(domain, &mut run, job, launch);
            }
        });
        match saved {
            Ok(()) => {
                model.sync_from_domain(domain);
                for pending in std::mem::take(&mut run.pending) {
                    settle_saved_launch(&mut run, pending, name_agent);
                }
                record_notice_dismissals_without_blocking_persist(store, domain);
            }
            // Nothing on this board waits for that save: the refresh catches up on its own.
            Err(_) if run.pending.is_empty() => *domain = baseline,
            Err(error) => {
                // Best effort: Cancel goes back to the board as it is on disk, without these.
                if let Ok(disk) = store.load() {
                    baseline.merge_tasks_from_disk(&disk);
                }
                let working = std::mem::take(domain);
                save_recovery.fail(baseline, working, error.to_string());
                // No board's form or draft caused this save, so none owns its recovery: the
                // banner is a proxy on the outer board and the input target, and Retry or
                // Cancel ends it without touching any open form.
                let error = save_recovery.error().unwrap_or("save failed").to_string();
                model.begin_proxy_save_recovery(&error);
                model.present_save_recovery(Some(&error));
                model.begin_bulk_dispatch(run);
                return Ok(());
            }
        }
    }
    let message = run.message();
    let settled = run.settled();
    if !settled {
        model.begin_bulk_dispatch(run);
    }
    if message != before || settled {
        model.input_target_mut().set_message(message);
    }
    Ok(())
}
