use crate::dispatch::{self, DispatchHost, HostKind};
use crate::domain::{is_http_url, DomainState, HumanStatus};
use crate::open::Opener;
use crate::save_recovery::SaveRecovery;
#[cfg(test)]
use crate::store::TaskStore;
use crate::ui::board::{
    apply_intent, board_intent_may_persist, resolve_board_command, BoardInputMode, BoardModel,
    CleanupPrompt, IntentOutcome,
};
use crate::ui::input::BoardIntent;
use std::io;
use std::time::Instant;

use crate::app::backend::BoardBackend;
use crate::app::bootstrap::{
    quick_capture_finished, record_notice_dismissals_without_blocking_persist,
};
use crate::app::cleanup::confirm::{
    begin_cleanup_merges, confirm_cleanup_and_save, CleanupChoice, MergeReport,
};
use crate::app::cleanup::{
    adopt_merge_method, close_converged_workspace, close_converged_workspaces,
    offer_bulk_cleanup_prompt_with_host, offer_cleanup_prompt_with_host, BulkCleanupOffer,
    CleanupOffer, CLEANUP_BUSY,
};
use crate::app::dispatch_flow::approve::approve_launch;
use crate::app::dispatch_flow::bulk::{start_bulk_dispatch, CLOSE_RUNNING, REPLY_RUNNING};
use crate::app::dispatch_flow::diff::open_diff_from_board;
use crate::app::dispatch_flow::elsewhere;
use crate::app::dispatch_flow::replies::{
    closing_candidates, deliver_closed_records, deliver_reply_after_start, reply_unblock_route,
};
use crate::app::dispatch_flow::start::{
    approve_review, ask_before_starting_waiting, open_relaunch_card, route_board_start,
};
use crate::app::dispatch_flow::{
    dispatch_running, launch_reviewer_from_board, report_released, run_board_dispatch,
    save_releasing, start_plain_and_save, REVIEW_LAUNCH_RUNNING,
};
use crate::app::persistence::{
    apply_board_intent_presenting_rejection, board_rejection_message, fail_board_save,
    refresh_before_mutation, BoardSaveContext,
};
use crate::app::runtime::load_baseline;
use crate::app::selection_drag::{copy_task_number_with, copy_typed_text};
use crate::app::session;

/// The real dispatch host for a board: launchers live beside the board's own store.
#[cfg(test)]
pub(in crate::app) fn board_dispatch_host(store: &TaskStore) -> dispatch::SystemDispatchHost {
    dispatch::SystemDispatchHost::detected(store.path())
}

/// Said when a task went away under the hands of whoever wanted something done to it.
pub(in crate::app) const NO_LONGER_HERE: &str = "that task is no longer here";
/// Said when somebody else took an archived task back first.
const ALREADY_RESTORED: &str = "that task was restored already · nothing undone";

/// Apply a board intent. Returns `true` when the board loop should quit.
///
/// In the quick-capture popup (`quick_capture`), the loop also quits once the capture
/// session has ended: the single choke point every key, mouse, and paste dispatch
/// passes through, so a persisted save or a discard closes the popup no matter which
/// route ended the draft.
#[cfg(test)]
pub(in crate::app) fn handle_board_intent(
    store: &TaskStore,
    domain: &mut DomainState,
    model: &mut BoardModel,
    intent: BoardIntent,
    save_recovery: &mut SaveRecovery<DomainState>,
    quick_capture: bool,
) -> io::Result<bool> {
    handle_board_intent_in(
        &session::SessionEnv::detect(),
        store,
        domain,
        model,
        intent,
        save_recovery,
        quick_capture,
    )
}

/// [`handle_board_intent`] in a session whose environment was read once at its start.
pub(in crate::app) fn handle_board_intent_in(
    env: &session::SessionEnv,
    store: &dyn BoardBackend,
    domain: &mut DomainState,
    model: &mut BoardModel,
    intent: BoardIntent,
    save_recovery: &mut SaveRecovery<DomainState>,
    quick_capture: bool,
) -> io::Result<bool> {
    if matches!(
        intent,
        BoardIntent::OpenArtifact | BoardIntent::OpenArtifactAt(_)
    ) {
        if !save_recovery.is_pending() {
            // The reducer first: like any other intent, this disarms a delete waiting for its
            // second `ctrl+x`.
            let _ = apply_intent(domain, model, intent.clone(), None);
            open_artifact(model, &intent, &env.opener, store);
        }
        return Ok(false);
    }
    if let BoardIntent::CopyTaskNumber(id) = intent {
        copy_task_number_with(domain, model, id, |text| env.clipboard.copy(text));
        return Ok(false);
    }
    let host_kind = env.host_kind;
    let Some(local) = store.local_store() else {
        return handle_board_intent_with_host(
            store,
            domain,
            model,
            intent,
            save_recovery,
            quick_capture,
            host_kind,
            &mut dispatch::NoDispatchHost,
            &mut |_| (),
        );
    };
    handle_board_intent_with_host(
        store,
        domain,
        model,
        intent,
        save_recovery,
        quick_capture,
        host_kind,
        &mut env.dispatch_host(local),
        // Detached: the board never waits on Herdr's agent detection.
        &mut |naming| drop(dispatch::spawn_agent_naming(host_kind, naming)),
    )
}

/// `o` on the selected artifact, or a click on one: open its target. Nothing is saved, and a
/// refusal takes the status row.
fn open_artifact(
    model: &mut BoardModel,
    intent: &BoardIntent,
    opener: &Opener,
    store: &dyn BoardBackend,
) {
    if let BoardIntent::OpenArtifactAt(index) = intent {
        // A row the page no longer shows opens nothing, never whatever is selected instead.
        if !model.select_artifact(*index) {
            return;
        }
    }
    let Some(artifact) = model.selected_artifact().cloned() else {
        if model.page_shows_artifacts() {
            model.set_message("tab to an artifact, then o opens it");
        }
        return;
    };
    let here = store.env_id();
    let not_here = store.local_store().is_none() && artifact.env.is_none();
    if not_here && !is_http_url(&artifact.target) {
        // This disk may hold another file at that path.
        model.set_message(crate::ui::terminal_text(&format!(
            "could not open {}: the file is on the board's own machine",
            artifact.target
        )));
        return;
    }
    match opener.open(&artifact, here.as_ref()) {
        Ok(()) => model.clear_message(),
        Err(refusal) => model.set_message(crate::ui::terminal_text(&refusal)),
    }
}

/// A decision card's `Enter` or option click becomes the option it runs; a choice key the card
/// does not offer does nothing. `None`: nothing to do. Other intents pass through.
fn resolve_cleanup_choice(model: &mut BoardModel, intent: BoardIntent) -> Option<BoardIntent> {
    model.resolve_card_choice(intent, Instant::now())
}

/// [`handle_board_intent`] over an explicit git/Herdr seam, so tests drive dispatch and
/// cleanup through the real boundary with a fake host.
#[allow(clippy::too_many_arguments)]
pub(in crate::app) fn handle_board_intent_with_host(
    store: &dyn BoardBackend,
    domain: &mut DomainState,
    model: &mut BoardModel,
    intent: BoardIntent,
    save_recovery: &mut SaveRecovery<DomainState>,
    quick_capture: bool,
    host_kind: HostKind,
    host: &mut impl DispatchHost,
    name_agent: &mut dyn FnMut(dispatch::AgentNaming),
) -> io::Result<bool> {
    let Some(intent) = resolve_board_command(model, intent) else {
        return Ok(false);
    };
    let Some(intent) = resolve_cleanup_choice(model, intent) else {
        return Ok(false);
    };
    match intent {
        BoardIntent::OpenSyncCard => {
            if !save_recovery.is_pending() && !model.open_sync_card() {
                model.set_message("nothing to settle");
            }
            return Ok(false);
        }
        BoardIntent::SyncKeepMine | BoardIntent::SyncKeepHome => {
            // Nothing of the board changes here: the change is on its way, or gone, and the board
            // that Home sends next shows what came of it.
            if let Some(trouble) = model.take_sync_card() {
                store.settle_sync(trouble, intent == BoardIntent::SyncKeepMine);
                if !store.has_delete_to_undo() {
                    model.clear_delete_notice_for(model.own_slot());
                }
            }
            return Ok(false);
        }
        BoardIntent::CloseSyncCard => {
            model.take_sync_card();
            return Ok(false);
        }
        BoardIntent::CopyTyped => {
            copy_typed_text(model);
            return Ok(false);
        }
        BoardIntent::DiscardTyped => {
            model.discard_typed_text();
            return Ok(false);
        }
        _ => {}
    }
    // `ctrl+s` on a page showing its BLOCKED or REVIEW section is the reply box's `ctrl+s` on an
    // empty box: open the box, then save it the same way (a refusal stays in the box).
    let intent = if intent == BoardIntent::PageReplyUnblock {
        if save_recovery.is_pending() || !model.open_page_reply_box() {
            return Ok(false);
        }
        BoardIntent::ReplySaveUnblock
    } else {
        intent
    };
    // What runs something for a task takes the store itself, which a board of another machine
    // does not have.
    let here = store.local_store();
    if here.is_none() && !save_recovery.is_pending() {
        if let Some(refusal) = elsewhere::refusal(&intent) {
            model.set_message(refusal);
            return Ok(false);
        }
    }
    if intent == BoardIntent::OpenDiff {
        if let Some(store) = here.filter(|_| !save_recovery.is_pending()) {
            // The reducer first: like any other intent, this disarms a delete waiting for its
            // second `ctrl+x`.
            let _ = apply_intent(domain, model, intent, None);
            open_diff_from_board(store, domain, model, host_kind, host);
        }
        return Ok(false);
    }
    let dispatch_target = if intent == BoardIntent::DispatchAgain {
        model.selected_id()
    } else {
        None
    };

    // Esc drops a `ctrl+d` still checking its worktrees: the newest thing on screen.
    if intent == BoardIntent::CloseLayer && model.cancel_cleanup_check() {
        model.set_message("cleanup check cancelled");
        return Ok(false);
    }
    let quit_requested = intent == BoardIntent::Quit
        || (intent == BoardIntent::CloseLayer && model.root_escape_requests_quit());
    // Quick capture retains its existing Ctrl+C exit. Pending recovery owns refusals and
    // its failure banner, so do not replace it with an ordinary dirty-edit message.
    if !quick_capture
        && !save_recovery.is_pending()
        && quit_requested
        && model.refuse_quit_with_unsaved_work()
    {
        return Ok(false);
    }
    // Quitting mid-send could cut a reply off before it reaches its agent.
    if quit_requested && model.replies_running() {
        model.set_message(format!("{REPLY_RUNNING} · quit when it finishes"));
        return Ok(false);
    }
    if quit_requested && model.workspace_closes_running() {
        model.set_message(format!("{CLOSE_RUNNING} · quit when it finishes"));
        return Ok(false);
    }
    // Quitting mid-run would leave launched agents without their records.
    if quit_requested && model.bulk_dispatch_running() {
        model.set_message(format!(
            "{} · quit when it finishes",
            dispatch_running(model)
        ));
        return Ok(false);
    }
    // Quitting mid-launch could interrupt a reviewer pane mid-setup.
    if quit_requested && model.review_launch_running() {
        model.set_message(format!("{REVIEW_LAUNCH_RUNNING} · quit when it finishes"));
        return Ok(false);
    }
    // A running cleanup finishes its git and Herdr steps before the board exits (bounded), so
    // no removed worktree is left without its cleaned marker. The run loop exits once due.
    if quit_requested && (model.cleanup_running() || model.merge_running()) {
        model.begin_quit_after_cleanup();
        return Ok(false);
    }

    // Quick capture: Esc on the expanded draft is the top-level cancel. The board's
    // collapse-to-line fallback would strand the popup on a retained one-line draft, so
    // the whole draft is discarded and the popup closes. Nested Escapes keep their own
    // semantics: an open scope dropdown maps to CancelFormDropdown, the inline step
    // editor owns its CancelEdit, and an unresolved save routes Esc to CancelSave before
    // this dispatch.
    if quick_capture
        && intent == BoardIntent::CancelEdit
        && !save_recovery.is_pending()
        && model.expanded_capture_open()
        && model.input_mode() != BoardInputMode::EditStep
    {
        let _ = apply_intent(domain, model, BoardIntent::CancelQuickAdd, None);
        return Ok(true);
    }

    // A running batch refuses another dispatch before anything reads the store.
    if matches!(
        intent,
        BoardIntent::DispatchAgain | BoardIntent::ConfirmDispatch
    ) && !save_recovery.is_pending()
        && model.bulk_dispatch_running()
    {
        model.set_message(format!(
            "{} · wait for it to finish",
            dispatch_running(model)
        ));
        return Ok(false);
    }

    // The one task that a verb is for, on the list of all Homes. The row that comes after it there may be
    // of anyone, so the verb is for this one or for none.
    let may_persist = !save_recovery.is_pending() && board_intent_may_persist(model, &intent);
    let on_page = model.input_mode() == BoardInputMode::TaskPage;
    let of_page = model.edit_target().filter(|_| on_page);
    let bound = of_page.or_else(|| model.selected_id()).filter(|id| {
        let is_row = on_page || model.input_mode() == BoardInputMode::Normal;
        // An undo is for a task only where that is archived, which it takes back then.
        let is_archived = || domain.get(*id).is_some_and(|task| task.archived);
        model.is_on_all()
            && may_persist
            && is_row
            && match intent {
                // Marks are nothing to it.
                BoardIntent::Undo => is_archived(),
                _ => !model.bulk_verb_active(),
            }
    });
    let baseline = if !may_persist {
        DomainState::new()
    } else {
        match load_baseline(store, domain, model) {
            Some(baseline) => baseline,
            None => return Ok(false),
        }
    };

    // Do not reload while a failed save is unresolved, because only navigation plus Retry/Cancel
    // are allowed there; otherwise, bring the durable record in before the intent is decided.
    if !save_recovery.is_pending() {
        refresh_before_mutation(&intent, &baseline, domain, model);
    }
    if let Some(id) = bound {
        // Somebody else may have restored it: this undo is then of nothing else.
        let is_there = baseline.get(id).is_some_and(|task| {
            !task.soft_deleted && (intent != BoardIntent::Undo || task.archived)
        });
        // A page stays on its task, also when the list has it no more.
        let is_moved = !on_page && model.selected_id() != Some(id);
        if !is_there || is_moved {
            domain.merge_tasks_from_disk(&baseline);
            model.sync_from_domain(domain);
            let is_restored =
                intent == BoardIntent::Undo && domain.get(id).is_some_and(|task| !task.archived);
            model.set_message(match is_restored {
                true => ALREADY_RESTORED,
                false => NO_LONGER_HERE,
            });
            return Ok(false);
        }
    }

    // `ctrl+d` in the feedback box approves the review: the feedback is stored first, then the
    // task completes the way `ctrl+d` completes it, cleanup card included. Nothing is sent.
    if intent == BoardIntent::ReplyApprove && !save_recovery.is_pending() {
        let target = model.reply_task_id().filter(|id| {
            model.reply_is_feedback()
                && domain
                    .get(*id)
                    .is_some_and(|task| task.status == HumanStatus::Review)
        });
        if let Some(id) = target {
            // Approve against the durable record: a round replaced elsewhere must refuse.
            domain.merge_tasks_from_disk(&baseline);
            model.sync_from_domain(domain);
            approve_review(
                store,
                domain,
                model,
                save_recovery,
                id,
                quick_capture,
                host_kind,
                host,
                name_agent,
            )?;
            return Ok(false);
        }
    }

    // `ctrl+d` waits for a running cleanup, whatever it targets: a marked set, a task with or
    // without a dispatch, here or in a project preview. Checked before any eligibility.
    if intent == BoardIntent::Complete && !save_recovery.is_pending() && model.cleanup_running() {
        model.set_message(CLEANUP_BUSY);
        return Ok(false);
    }

    // A cleanup has nothing to offer elsewhere: a completion there is only that.
    let cleans = here.filter(|_| intent == BoardIntent::Complete && !save_recovery.is_pending());
    if let Some(store) = cleans.filter(|_| model.bulk_verb_active()) {
        match offer_bulk_cleanup_prompt_with_host(domain, model, host_kind, host) {
            Ok(BulkCleanupOffer::Prompted) => {
                adopt_merge_method(store, model);
                return Ok(false);
            }
            Ok(BulkCleanupOffer::MissingConverged {
                done,
                missing,
                workspaces,
            }) => {
                let dispatches = model.bulk_dispatch_slot();
                let released = match save_releasing(store, domain, &dispatches, host_kind, host) {
                    Ok(released) => released,
                    Err(error) => {
                        fail_board_save(domain, model, save_recovery, baseline, error.to_string());
                        return Ok(false);
                    }
                };
                model.sync_from_domain(domain);
                let started = report_released(&released, name_agent);
                close_converged_workspaces(model, (done, missing), workspaces, started, host);
                record_notice_dismissals_without_blocking_persist(store, domain);
                return Ok(false);
            }
            Ok(BulkCleanupOffer::Busy) => {
                model.set_message(CLEANUP_BUSY);
                return Ok(false);
            }
            Ok(BulkCleanupOffer::Checking) => return Ok(false),
            Ok(BulkCleanupOffer::None) => {}
            Err(error) => {
                model.set_message(board_rejection_message(&error));
                return Ok(false);
            }
        }
    }

    if let Some(store) = cleans {
        if let Some(target) = model.selected_id() {
            match offer_cleanup_prompt_with_host(domain, model, target, host_kind, host) {
                Ok(CleanupOffer::Prompted) => {
                    adopt_merge_method(store, model);
                    return Ok(false);
                }
                Ok(CleanupOffer::MissingConverged {
                    result,
                    close_workspace,
                }) => {
                    let dispatches = model.bulk_dispatch_slot();
                    let released = match save_releasing(store, domain, &dispatches, host_kind, host)
                    {
                        Ok(released) => released,
                        Err(error) => {
                            fail_board_save(
                                domain,
                                model,
                                save_recovery,
                                baseline,
                                error.to_string(),
                            );
                            return Ok(false);
                        }
                    };
                    model.sync_from_domain(domain);
                    let started = report_released(&released, name_agent);
                    close_converged_workspace(model, &result, close_workspace, started, host);
                    record_notice_dismissals_without_blocking_persist(store, domain);
                    return Ok(false);
                }
                Ok(CleanupOffer::Busy) => {
                    model.set_message(CLEANUP_BUSY);
                    return Ok(false);
                }
                Ok(CleanupOffer::Checking) => return Ok(false),
                Ok(CleanupOffer::None) => {}
                Err(error) => model.set_message(error.to_string()),
            }
        }
    }

    if matches!(
        intent,
        BoardIntent::ConfirmCleanup | BoardIntent::KeepCleanup | BoardIntent::MergeCleanup
    ) && !save_recovery.is_pending()
    {
        // The card already confirmed: it now reports the run, and only Esc acts on it. While
        // `m` merges, the card waits for gh and takes no choice.
        if model.cleanup_run().is_some()
            || model.cleanup_prompt().is_some_and(CleanupPrompt::merging)
        {
            return Ok(false);
        }
        let Some(store) = here else {
            return Ok(false);
        };
        if intent == BoardIntent::MergeCleanup {
            begin_cleanup_merges(store, domain, model, host);
            return Ok(false);
        }
        let clean = intent == BoardIntent::ConfirmCleanup;
        let merges = MergeReport::default();
        confirm_cleanup_and_save(
            store,
            domain,
            model,
            save_recovery,
            baseline,
            CleanupChoice { clean, merges },
            host_kind,
            host,
            name_agent,
        );
        return Ok(false);
    }

    // OpenCapture needs the invocation snapshot `load_board` seeded the board with
    // scope and provenance: the reducer stores it on `model.capture_snapshot` at
    // open and reads it back at ConfirmEdit, so a `None` here is what silently turned board
    // `a` into a no-op save that still reported success.
    // `y` on the start-anyway card: replay the start that asked, past the after check once.
    if intent == BoardIntent::ConfirmDispatch && !save_recovery.is_pending() {
        if let Some(start) = model
            .dispatch_prompt()
            .and_then(|prompt| prompt.start_anyway.clone())
        {
            model.take_dispatch_prompt();
            model.start_anyway = true;
            let replayed = handle_board_intent_with_host(
                store,
                domain,
                model,
                start.intent,
                save_recovery,
                quick_capture,
                host_kind,
                host,
                name_agent,
            );
            model.start_anyway = false;
            return replayed;
        }
    }
    if intent == BoardIntent::ConfirmDispatch && !save_recovery.is_pending() {
        if let Some(store) = here {
            start_bulk_dispatch(
                store,
                domain,
                model,
                save_recovery,
                baseline,
                host_kind,
                host,
                name_agent,
            )?;
        }
        return Ok(false);
    }

    // `n` on the relaunch card: start the task, leave its agent alone.
    if intent == BoardIntent::StartWithoutRelaunch && !save_recovery.is_pending() {
        if let Some(relaunch) = model
            .dispatch_prompt()
            .and_then(|prompt| prompt.relaunch.clone())
        {
            model.take_dispatch_prompt();
            start_plain_and_save(
                store,
                domain,
                model,
                save_recovery,
                baseline,
                &[relaunch.task_id],
                &[],
                relaunch.any_status,
                false,
                host_kind,
                host,
            );
        }
        return Ok(false);
    }

    if intent == BoardIntent::DispatchAgain && !save_recovery.is_pending() {
        if let Some(store) = here {
            run_board_dispatch(
                store,
                domain,
                model,
                save_recovery,
                dispatch_target,
                true,
                host_kind,
                host,
                name_agent,
            );
        }
        return Ok(false);
    }

    if intent == BoardIntent::ApproveLaunch && !save_recovery.is_pending() {
        approve_launch(
            store,
            domain,
            model,
            save_recovery,
            baseline,
            host_kind,
            host,
            name_agent,
        );
        return Ok(false);
    }

    if intent == BoardIntent::LaunchReviewer && !save_recovery.is_pending() {
        if let Some(store) = here {
            launch_reviewer_from_board(store, domain, model, host_kind, host, name_agent)?;
        }
        return Ok(false);
    }

    // A start of a task that still waits on others asks first.
    if matches!(
        intent,
        BoardIntent::PrimaryVerb | BoardIntent::SetStatus(HumanStatus::Started)
    ) && !save_recovery.is_pending()
        && !model.focus_is_archived()
        && ask_before_starting_waiting(domain, model, &intent)
    {
        return Ok(false);
    }

    // A start on an assigned task dispatches it, asks before relaunching a gone agent, or
    // opens the bulk start card; everything else is the reducer's plain status change.
    if matches!(
        intent,
        BoardIntent::PrimaryVerb | BoardIntent::SetStatus(HumanStatus::Started)
    ) && !save_recovery.is_pending()
        && !model.focus_is_archived()
        && route_board_start(
            store,
            domain,
            model,
            save_recovery,
            &baseline,
            intent != BoardIntent::PrimaryVerb,
            host_kind,
            host,
            name_agent,
        )
    {
        return Ok(false);
    }

    // The reply box's `ctrl+s` on a task with an agent unblocks to started, not ready: a
    // running agent gets a plain start; otherwise the reply is stored first and the task
    // then dispatches, or asks before relaunching a gone agent.
    let mut after_reply = None;
    let mut reply_no_launch = None;
    // A plain start because the agent still runs: the record's replies go to it once the
    // start is durable. Shift+Enter (save only) never sends; the record's close sends them all.
    let mut deliver_to = None;
    let intent = if intent == BoardIntent::ReplySaveUnblock && !save_recovery.is_pending() {
        // Route against the durable record: an assignment made elsewhere must launch.
        domain.merge_tasks_from_disk(&baseline);
        model.sync_from_domain(domain);
        match reply_unblock_route(domain, model, host_kind, host) {
            None => intent,
            // The agent it would launch is the board's own machine's to launch: ready says so.
            Some((_, route, _)) if here.is_none() && route != dispatch::StartRoute::Plain => intent,
            Some((id, dispatch::StartRoute::Plain, check)) => {
                deliver_to = Some((id, check));
                BoardIntent::ReplySaveStart
            }
            Some((_, dispatch::StartRoute::NoLaunch { reason }, _)) => {
                reply_no_launch = Some(reason);
                BoardIntent::ReplySaveStart
            }
            Some((id, route, _)) => {
                after_reply = Some((id, route));
                // A review keeps its send-back through this save: an empty box with a failed
                // check still launches.
                if model.reply_is_feedback() {
                    BoardIntent::ReplySaveBeforeLaunch
                } else {
                    BoardIntent::ReplySave
                }
            }
        }
    } else {
        intent
    };

    // Leaving a block outside the reply box (`ctrl+b`, `ctrl+s`, palette set status) sends the agent the
    // block's replies once the change is durable, like the box's `ctrl+s`.
    let mut closing = if !save_recovery.is_pending()
        && matches!(
            intent,
            BoardIntent::ToggleBlock
                | BoardIntent::PrimaryVerb
                | BoardIntent::SetStatus(HumanStatus::Ready | HumanStatus::Started)
        ) {
        closing_candidates(domain, model.verb_target_ids())
    } else {
        Vec::new()
    };

    let resolves_recovery = match intent {
        BoardIntent::RetrySave => Some(true),
        BoardIntent::CancelSave => Some(false),
        _ => None,
    };

    let loaded_snapshot;
    let snapshot_for_intent = if !save_recovery.is_pending() && intent == BoardIntent::OpenCapture {
        loaded_snapshot = store.snapshot(domain);
        Some(&loaded_snapshot)
    } else {
        None
    };

    // A completion the reducer made starts what it released, decided in the save.
    let mut released = Vec::new();
    // On another machine than the store's, that one decides it, and says what it started.
    let mut started_there = None;
    let dispatches = model.bulk_dispatch_slot();
    let outcome = apply_board_intent_presenting_rejection(
        domain,
        model,
        save_recovery,
        BoardSaveContext {
            baseline,
            intent,
            snapshot: snapshot_for_intent,
        },
        |state| {
            let saved = match here {
                Some(store) => save_releasing(store, state, &dispatches, host_kind, host)
                    .map(|started| released.extend(started)),
                None => store.merge_save(state).map(|note| started_there = note),
            };
            saved.map_err(|error| error.to_string())
        },
    );
    if outcome == IntentOutcome::Persisted {
        if here.is_none() {
            store.adopt_settings(model);
            model.sync_from_domain(domain);
            if !store.has_delete_to_undo() {
                model.clear_delete_notice_for(model.own_slot());
            }
        }
        if let Some(note) = report_released(&released, name_agent).or(started_there) {
            model.set_message(note);
        }
    }
    // A reply whose save failed keeps its start for save recovery: Retry resumes it, Cancel
    // drops it with the rolled-back reply.
    // A delivery waits on the same recovery: Retry sends it once, against a fresh check.
    // So does a status change outside the box that closed a record.
    match resolves_recovery {
        Some(false) => {
            model.pending_reply_start = None;
            model.pending_reply_delivery = None;
            model.pending_closing.clear();
        }
        Some(true) if outcome == IntentOutcome::Persisted && !save_recovery.is_pending() => {
            closing.append(&mut model.pending_closing);
            if let Some(target) = model.pending_reply_start.take() {
                after_reply = domain
                    .get(target)
                    .filter(|task| task.agent_assignee().is_some() && !task.archived)
                    .map(|task| {
                        let route = dispatch::start_route(
                            domain,
                            task,
                            crate::domain::OWNER,
                            host_kind,
                            host,
                        );
                        (target, route)
                    });
            }
            if let Some(target) = model.pending_reply_delivery.take() {
                deliver_to = domain.get(target).map(|task| {
                    let (_, check) = dispatch::ask_after_agent(task, host_kind, host);
                    (target, check)
                });
            }
        }
        _ => {}
    }
    if save_recovery.is_pending() {
        if let Some((target, _)) = after_reply.take() {
            model.pending_reply_start = Some(target);
        }
        if let Some((target, _)) = deliver_to.take() {
            model.pending_reply_delivery = Some(target);
        }
        model.pending_closing.append(&mut closing);
    }
    if outcome == IntentOutcome::Persisted {
        record_notice_dismissals_without_blocking_persist(store, domain);
        if let Some(reason) = reply_no_launch {
            model.set_message(dispatch::no_launch_message(reason));
        }
        if let Some((target, check)) = deliver_to.take() {
            if here.is_some() {
                deliver_reply_after_start(domain, model, target, &check, host_kind, host);
            } else {
                model.set_message(elsewhere::REPLIES_ELSEWHERE);
            }
        }
        if !save_recovery.is_pending() {
            let line = match here {
                Some(_) => deliver_closed_records(domain, model, &closing, host_kind, host),
                None => elsewhere::undelivered(domain, &closing),
            };
            if let Some(line) = line {
                model.set_message(line);
            }
        }
        if let Some((target, route)) = after_reply.filter(|_| !save_recovery.is_pending()) {
            if let dispatch::StartRoute::AgentGone { assignee } = route {
                // The reply box unblocks: any status but started moves.
                open_relaunch_card(domain, model, target, assignee, true);
            } else if let Some(baseline) = load_baseline(store, domain, model) {
                // The start lands on that fresh read.
                let launches = here.filter(|_| route == dispatch::StartRoute::Dispatch);
                if let Some(store) = launches {
                    run_board_dispatch(
                        store,
                        domain,
                        model,
                        save_recovery,
                        Some(target),
                        false,
                        host_kind,
                        host,
                        name_agent,
                    );
                } else {
                    // Only a resumed start lands here: its agent turned out to be running, or
                    // dispatch cannot work here. The start sends the closed record's replies.
                    let started = start_plain_and_save(
                        store,
                        domain,
                        model,
                        save_recovery,
                        baseline,
                        &[target],
                        &[],
                        true,
                        false,
                        host_kind,
                        host,
                    );
                    if let (Some(_), dispatch::StartRoute::NoLaunch { reason }) = (started, route) {
                        model.set_message(dispatch::no_launch_message(reason));
                    }
                }
            } else {
                // The reply is on disk already: say which half happened.
                model.set_message("reply saved · not started: can't read the task store");
            }
        }
    }
    // A launch that asked for its machine goes on once that very answer is saved. Without one a
    // refused choice, or a machine somebody else chose meanwhile, launches nothing.
    if let (Some(answer), Some(store)) = (model.take_launch_answer(), here) {
        let task = domain.get(answer.id);
        let sent = task.and_then(|task| task.env.as_ref()) == Some(&answer.env);
        if sent && !save_recovery.is_pending() {
            run_board_dispatch(
                store,
                domain,
                model,
                save_recovery,
                Some(answer.id),
                answer.again,
                host_kind,
                host,
                name_agent,
            );
        }
    }
    if outcome == IntentOutcome::UndoElsewhere && model.is_on_all() {
        // What was done last there may be anybody's. On the list only an archived task is taken back this
        // way, and this one is not archived any more.
        model.sync_from_domain(domain);
        model.set_message(ALREADY_RESTORED);
    } else if matches!(
        outcome,
        IntentOutcome::UndoElsewhere | IntentOutcome::UndoDeleteElsewhere
    ) {
        let undone = match outcome == IntentOutcome::UndoDeleteElsewhere {
            true => store.undo_delete(domain),
            false => store.undo(domain),
        };
        if undone.is_ok() {
            model.sync_from_domain(domain);
        }
        if !store.has_delete_to_undo() {
            // A notice that stays while the network is away is still about that one delete.
            model.clear_delete_notice_for(model.own_slot());
        }
        model.set_message(undone.unwrap_or_else(|refusal| refusal.to_string()));
    }
    match outcome {
        IntentOutcome::Quit => Ok(true),
        IntentOutcome::Persist
        | IntentOutcome::Persisted
        | IntentOutcome::UndoElsewhere
        | IntentOutcome::UndoDeleteElsewhere
        | IntentOutcome::None => Ok(quick_capture && quick_capture_finished(model)),
    }
}
