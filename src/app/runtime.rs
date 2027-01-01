use crate::dispatch::{self, DispatchHost, HostKind};
use crate::domain::DomainState;
use crate::save_recovery::SaveRecovery;
use crate::store::{StoreError, TaskStore};
use crate::ui::board::BoardModel;
use crate::ui::mouse::{enable_terminal_input, keyboard_enhancement_supported};
use crate::ui::scheduler;
use crossterm::event::Event;
use ratatui_core::layout::Rect;
use std::error::Error;
use std::io;
use std::time::{Duration, Instant};

use crate::app::backend::{as_owner_of, BoardBackend, BoardStamp};
use crate::app::cleanup::checks::land_cleanup_checks_with_host;
use crate::app::cleanup::confirm::land_cleanup_merges_with_host;
use crate::app::cleanup::land_workspace_closes;
use crate::app::cleanup::runs::finish_queued_cleanup_with_host;
use crate::app::dispatch_flow::bulk::land_bulk_dispatch_with_host;
use crate::app::dispatch_flow::dispatch_running;
use crate::app::dispatch_flow::focus::land_focus;
use crate::app::dispatch_flow::land_review_launch;
use crate::app::dispatch_flow::replies::land_replies;
use crate::app::session;
use crate::app::terminal::{terminal_area, TerminalSession};

/// What the board's wait for input answered.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum FramePoll {
    /// Nothing arrived inside the poll window: tick the background work and come round again.
    Idle,
    /// An event is queued and ready to read.
    Event,
}

/// The board loop's input-wait duration for one frame.
///
/// `active_animations` is true while a text-drag autoscroll is armed, so the wait
/// shortens to the scheduler's animation tick.
/// Wired straight through [`scheduler::next_wait`] rather than a fixed constant -- the base
/// tick and the short-tick floor stay the Frame Scheduler's, not a second copy in the loop.
pub fn board_poll_duration(active_animations: bool) -> Duration {
    scheduler::next_wait(active_animations, scheduler::DEFAULT_BASE_TICK)
}

/// Paint once at the settled size, then yield the event that interrupted a resize burst.
///
/// `run_board` uses this after [`scheduler::coalesce_resizes`] so a key or click typed
/// during a pane-edge drag is not dispatched against the pre-resize layout.
pub fn take_pending_after_paint<E>(
    pending: &mut Option<Event>,
    paint: impl FnOnce() -> Result<(), E>,
) -> Result<Option<Event>, E> {
    let Some(event) = pending.take() else {
        return Ok(None);
    };
    paint()?;
    Ok(Some(event))
}

/// One board frame in the only order survives: **settle, paint, wait**.
///
/// The settle lives here rather than at the caller's convenience because the *placement* is
/// the property, not the arithmetic. `run_board`'s loop body is a run of `continue`s -- an
/// unmapped key, an area gate, a mouse that hit nothing, and above all the poll timeout -- and
/// a settle that ended up behind any of them would wait on an event that a user who walked
/// away never produces. Owning the paint and the wait is what makes that impossible to get
/// wrong: the wait cannot answer [`FramePoll::Idle`] without the settle having already run,
/// because both are inside this call.
///
/// So the guard is structural. Moving the settle out of here to "handle it after the event"
/// means changing this signature, and the tests that drive it (`tests/e2e_persist.rs`: the
/// idle frame, and the settle-before-paint order) stop building.
///
/// This function also owns the poll duration: it computes
/// [`board_poll_duration`] itself and hands it to `wait`, so the call site cannot substitute a
/// fixed constant of its own -- the only way to change the wait is to change this function.
pub fn board_frame(
    model: &mut BoardModel,
    paint: impl FnOnce(&BoardModel) -> io::Result<()>,
    wait: impl FnOnce(Duration) -> io::Result<bool>,
    active_animations: bool,
) -> io::Result<FramePoll> {
    model.poll_base_picker_results();
    model.poll_cleanup_check();
    model.poll_dispatch_checks();
    model.poll_update_check();
    paint(model)?;
    if wait(board_poll_duration(active_animations))? {
        Ok(FramePoll::Event)
    } else {
        Ok(FramePoll::Idle)
    }
}

/// One frame plus, only on `FramePoll::Idle`, the store-only revalidation).
///
/// `run_board`'s loop calls this and nothing else to decide whether a tick was idle; there is
/// no separate call the loop makes only when idle for a later edit to drop in silence, unlike
/// the shape a prior round left (`board_frame`, then a sibling `revalidate_board_from_store`
/// call in the loop's own `if poll == FramePoll::Idle` arm) that a test exercising both calls
/// only through their own bodies could never prove `run_board` actually wired together. A test
/// that drives this one function and observes the merge lands exactly the same assertion
/// `run_board`'s own Idle branch depends on, because it is the same code, not a copy of it.
#[allow(clippy::too_many_arguments)]
pub fn board_idle_tick(
    model: &mut BoardModel,
    paint: impl FnOnce(&BoardModel) -> io::Result<()>,
    wait: impl FnOnce(Duration) -> io::Result<bool>,
    store: &dyn BoardBackend,
    domain: &mut DomainState,
    watch: &mut StoreWatch,
    save_recovery: &SaveRecovery<DomainState>,
    active_animations: bool,
) -> io::Result<FramePoll> {
    model.expire_ephemeral_message();
    model.expire_delete_notice();
    let poll = board_frame(model, paint, wait, active_animations)?;
    if poll == FramePoll::Idle {
        // Links come and go without a word in the store.
        model.set_present(store.present());
        revalidate_board_from_store(store, domain, model, watch, save_recovery);
    }
    Ok(poll)
}

/// `env` as a board of `store` runs in it: with a way to the runners that are connected to it.
pub(in crate::app) fn board_session_env(
    store: &dyn BoardBackend,
    env: session::SessionEnv,
) -> session::SessionEnv {
    env.reaching_runners(store)
}

pub(in crate::app) fn run_board_loop(
    store: impl BoardBackend,
    domain: DomainState,
    model: BoardModel,
    quick_capture: bool,
) -> Result<(), Box<dyn Error>> {
    let env = board_session_env(&store, session::SessionEnv::detect());
    run_loop(|area| session::BoardSession::new(store, domain, model, quick_capture, env, area))
}

/// Step what `open` makes for the size of the terminal, until it quits.
pub(in crate::app) fn run_loop<T: session::Turns>(
    open: impl FnOnce(Rect) -> T,
) -> Result<(), Box<dyn Error>> {
    // Every idle tick revalidates the store -- a `stat` on tsk.json, and only when its
    // mtime/size changed does it pay for `store.load()` + `merge_tasks_from_disk` +
    // `sync_from_domain` (see [`revalidate_board_from_store`]) -- so a quick-capture popup
    // (a separate process writing the same file) becomes visible on an open, idle board
    // without this board ever running a persisting intent. Save recovery still gates that
    // off via `board_background_work_allowed`.

    // Query before the alternate screen is entered: it can block on a terminal round-trip,
    // and a blank alternate screen is what the user would be staring at meanwhile.
    let keyboard_enhancement = keyboard_enhancement_supported();
    let mut terminal_session = TerminalSession::enter_live()?;
    let mut input = enable_terminal_input(keyboard_enhancement)?;
    let area = terminal_area(terminal_session.terminal_mut())?;
    let mut session = open(area);
    let mut events = session::TerminalEvents;
    while session.step(terminal_session.terminal_mut(), &mut input, &mut events)?
        == session::Step::Continue
    {}
    Ok(())
}

/// Whether save recovery permits the board to apply background state changes.
pub(in crate::app) fn board_background_work_allowed(recovery: &SaveRecovery<DomainState>) -> bool {
    !recovery.is_pending()
}

/// How long the idle tick leaves a document alone once reading it failed twice running.
const REFUSED_DOCUMENT_RETRY: Duration = Duration::from_secs(5);

/// Cheap idle-tick change detector for the store's on-disk document.
///
/// Holds the last-seen [`BoardStamp`], for a store `tsk.json`'s signature, so the frame loop's Idle
/// branch -- which runs about 4 times a second --
/// pays for a `stat`, not a parse, on every tick where nothing changed.
#[derive(Debug, Default, Clone, Copy, PartialEq, Eq)]
pub struct StoreWatch {
    last_seen: Option<BoardStamp>,
    refused: Option<RefusedDocument>,
}

/// A document the idle tick could not read, so it is not parsed again on every tick.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct RefusedDocument {
    signature: BoardStamp,
    failures: u32,
    next_try: Instant,
}

impl StoreWatch {
    /// Unseeded: the first check always reports changed. Prefer [`Self::seeded`] right after a
    /// load so the first idle tick does not immediately re-merge what was just read.
    pub fn new() -> Self {
        Self::default()
    }

    /// Seed from the store's current on-disk signature (e.g. right after `load_board()`).
    pub fn seeded(store: &dyn BoardBackend) -> Self {
        Self {
            last_seen: Some(store.stamp()),
            refused: None,
        }
    }

    /// `Some(signature)` when the store's on-disk signature differs from what was last
    /// recorded; `None` when unchanged. Does **not** update `last_seen` -- call
    /// [`Self::record`] with the returned signature only once the load it gates actually
    /// succeeds, so a failed read never counts as caught up.
    pub(in crate::app) fn poll(&self, store: &dyn BoardBackend) -> Option<BoardStamp> {
        let current = store.stamp();
        if Some(current) == self.last_seen {
            None
        } else {
            Some(current)
        }
    }

    /// The signature last merged into the board.
    pub(in crate::app) fn merged(&self) -> Option<BoardStamp> {
        self.last_seen
    }

    /// Record a signature already returned by [`Self::poll`], after the load it gated
    /// succeeded.
    fn record(&mut self, signature: BoardStamp) {
        self.last_seen = Some(signature);
        self.refused = None;
    }

    /// Whether the document `signature` names failed twice and its next try is not due yet.
    fn waits(&self, signature: BoardStamp, now: Instant) -> bool {
        self.refused
            .is_some_and(|refused| refused.signature == signature && now < refused.next_try)
    }

    /// Note a failed read of the document `signature` names, and whether it failed before. The
    /// first failure is tried again on the next tick: a writer may have been in the way. From
    /// the second on, the same document waits [`REFUSED_DOCUMENT_RETRY`]; another one does not.
    fn refuse(&mut self, signature: BoardStamp, now: Instant) -> bool {
        let failures = match self.refused {
            Some(refused) if refused.signature == signature => refused.failures.saturating_add(1),
            _ => 1,
        };
        let again = failures > 1;
        self.refused = Some(RefusedDocument {
            signature,
            failures,
            next_try: if again {
                now + REFUSED_DOCUMENT_RETRY
            } else {
                now
            },
        });
        again
    }
}

/// On the frame loop's Idle branch: revalidate the store cheaply, no host calls.
///
/// Only when [`StoreWatch::poll`] reports a changed signature does this pay for
/// `store.load()` + [`DomainState::merge_tasks_from_disk`] + [`BoardModel::sync_from_domain`],
/// so a quick-capture popup (a separate process writing the same `tsk.json`) becomes
/// visible on an open, idle board without a persisting intent from this board and without a
/// host call.
///
/// Skips entirely while a failed save owns the displayed working state
/// ([`board_background_work_allowed`]): reloading disk under save recovery would replace the
/// working state the user is retrying. An open edit session is never redirected either --
/// `sync_from_domain` reanchors selection by id and never touches the edit binding.
///
/// A failed `store.load()` does not advance the watch: the signature [`StoreWatch::poll`]
/// observed is recorded only once a load of it succeeded and merged. The same document is tried
/// again on the next tick, then every [`REFUSED_DOCUMENT_RETRY`]; a new one at once. From the
/// second failure the status row says why, until a read succeeds
/// ([`BoardModel::set_store_trouble`]).
///
/// Returns whether a merge actually ran, so tests can assert the cheap path stayed cheap.
pub fn revalidate_board_from_store(
    store: &dyn BoardBackend,
    domain: &mut DomainState,
    model: &mut BoardModel,
    watch: &mut StoreWatch,
    save_recovery: &SaveRecovery<DomainState>,
) -> bool {
    revalidate_board_at(store, domain, model, watch, save_recovery, Instant::now())
}

/// [`revalidate_board_from_store`] at `now`, so tests move the clock.
pub(in crate::app) fn revalidate_board_at(
    store: &dyn BoardBackend,
    domain: &mut DomainState,
    model: &mut BoardModel,
    watch: &mut StoreWatch,
    save_recovery: &SaveRecovery<DomainState>,
    now: Instant,
) -> bool {
    // A Home whose board is not open gets one whole, with its place, and not by a merge.
    if !board_background_work_allowed(save_recovery) || model.is_home_closed() {
        return false;
    }
    // Work that landed on the preview seat read the store for its own board.
    model.adopt_seat_messages();
    let trouble = model.store_trouble().is_some();
    let signature = match watch.poll(store) {
        Some(signature) => signature,
        // A file made readable again keeps its signature: what a refused read showed on the
        // status row clears only by reading it.
        None if trouble => store.stamp(),
        None => return false,
    };
    // A key that read the store since has cleared the trouble: catch up at once.
    if trouble && watch.waits(signature, now) {
        return false;
    }
    // The document on disk is `domain`'s own merge-save: the merge under that save's lock
    // already put everything it holds into `domain`, so there is nothing to read.
    let own = domain.merge_saved_signature();
    if own.is_some() && BoardStamp::Store(own) == signature && !trouble {
        model.sync_from_domain(domain);
        watch.record(signature);
        return false;
    }
    let disk = match store.latest() {
        Ok(disk) => disk,
        Err(error) => {
            // A store may only have been in the way of its writer. A link that ended has ended.
            let away = matches!(error, StoreError::Away(_));
            if watch.refuse(signature, now) || away {
                model.set_store_trouble(store_trouble(&error));
            }
            return false;
        }
    };
    model.set_store_trouble(None);
    store.adopt_settings(model);
    // By the name that came with that board, which may be another one than before.
    as_owner_of(store, || {
        domain.merge_tasks_from_disk(&disk);
        model.sync_from_domain(domain);
    });
    watch.record(signature);
    true
}

/// What the status row says while the store cannot be read. `None` for a store file removed
/// under an open board, which the next save writes back.
fn store_trouble(error: &StoreError) -> Option<String> {
    let reason = match error {
        StoreError::Missing { .. } => return None,
        StoreError::Away(reason) => return Some(reason.clone()),
        StoreError::UnsupportedFormat { found, supported } if found > supported => {
            return Some(
                "the task store was written by a newer tsk · quit and reopen the board".into(),
            );
        }
        StoreError::Json(error) => format!("broken JSON at line {}", error.line()),
        StoreError::Io(error) => error.to_string(),
        error => error.to_string(),
    };
    Some(format!(
        "can't read the task store: {reason} · nothing changed"
    ))
}

/// Load the save baseline for a mutating intent. A store that cannot be read refuses the intent
/// on the status row (`None`, nothing changed) and never ends the board: exiting would drop
/// open drafts, and kill launches whose records are still to be saved. A store file removed
/// under an open board is no reason to refuse: `domain` holds what it held, and the save writes
/// it back ([`TaskStore::reload_merge_save`]). The board of a machine that is away takes nothing.
///
/// Call it before the intent changes anything: the refusal says nothing changed.
pub(in crate::app) fn load_baseline(
    store: &dyn BoardBackend,
    domain: &DomainState,
    model: &mut BoardModel,
) -> Option<DomainState> {
    let error = match store.fresh() {
        Ok(baseline) => {
            model.set_store_trouble(None);
            return Some(baseline);
        }
        Err(error) => error,
    };
    let Some(trouble) = store_trouble(&error) else {
        model.set_store_trouble(None);
        return Some(domain.clone());
    };
    // The refusal is the newest word on the status row, and stays once other messages go.
    if model.bulk_dispatch_running() {
        model.set_message(format!("{trouble} · {}", dispatch_running(model)));
    } else {
        model.clear_message();
    }
    model.set_store_trouble(Some(trouble));
    None
}

/// The board loop's background work before each paint, on the board thread: landed branch
/// lookups, replies, queued cleanups, and dispatch outcomes.
#[allow(clippy::too_many_arguments)]
pub(in crate::app) fn board_background_step(
    store: &TaskStore,
    domain: &mut DomainState,
    model: &mut BoardModel,
    save_recovery: &mut SaveRecovery<DomainState>,
    host_kind: HostKind,
    host: &mut impl DispatchHost,
    name_agent: &mut dyn FnMut(dispatch::AgentNaming),
) -> io::Result<()> {
    model.poll_base_picker_results();
    model.poll_dispatch_checks();
    land_replies(model);
    land_workspace_closes(model);
    land_review_launch(model, name_agent);
    land_focus(model);
    land_cleanup_checks_with_host(
        store,
        domain,
        model,
        save_recovery,
        host_kind,
        host,
        name_agent,
    )?;
    finish_queued_cleanup_with_host(store, domain, model, save_recovery, host_kind, host)?;
    land_cleanup_merges_with_host(
        store,
        domain,
        model,
        save_recovery,
        host_kind,
        host,
        name_agent,
    );
    land_bulk_dispatch_with_host(store, domain, model, save_recovery, name_agent)
}
