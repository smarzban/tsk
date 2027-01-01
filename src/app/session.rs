//! The board's event loop as a driver over any terminal backend and event source.
//!
//! `run_board_loop` steps one [`BoardSession`] over the real terminal; tests step the same
//! session over a `TestBackend` and scripted events, so what the loop paints, how often, and
//! what a drag copies are pinned on the production path rather than on a copy of it.
//!
//! A frame paints only when something changed: an input event (bare pointer motion aside), a
//! background result the model asked to show, work still in flight, or an age label due to
//! tick over. An idle board on a quiet store paints nothing.

use std::cell::RefCell;
use std::io::{self, Write};
use std::rc::Rc;
use std::time::{Duration, Instant};

use crossterm::event::{Event, KeyCode, KeyModifiers};
use ratatui_core::backend::Backend;
use ratatui_core::layout::{Position, Rect};
use ratatui_core::terminal::Terminal;

use super::backend::{BoardBackend, LocalBoardBackend, RemoteBoardBackend};
use super::worker_hub::{WorkerHub, WorkerWaker};
use super::{board_background_step, mouse_intent_target};
use super::{
    board_idle_tick, board_key_intent, board_mouse_click_intent_after_focus, board_paste_intent,
    board_scrollbar_mouse_route, board_takes_key, clamp_position_to_area, copy_drag_selection,
    dispatch_board_intent_in, drag_content_area, handle_board_intent_in, redraw_on_request,
    sync_frame_presentation, take_pending_after_paint, tick_drag_autoscroll, BoardDispatchRoute,
    BoardIntentTarget, FramePoll, ReflowRowClick, RoutedBoardIntent, StoreWatch,
};
use crate::cli::home::Failure;
use crate::dispatch::{self, ExecutionRouter, HostKind, SystemDispatchHost};
use crate::domain::DomainState;
use crate::linked_branches::LinkedBranches;
use crate::open::Opener;
use crate::save_recovery::SaveRecovery;
use crate::store::TaskStore;
use crate::ui::board::{draw_board, BoardModel};
use crate::ui::input::BoardIntent;
use crate::ui::mouse::{
    focused_mouse_area, home_target_at, map_responsive_board_mouse, press_on_focused_surface,
    wide_mouse_focus_intent, ScrollbarMouse, TerminalInputGuard,
};
use crate::ui::render::{QueueHitMap, QueueHitTarget};
use crate::ui::scheduler;
use crate::ui::text_select::{frame_rows, FrameRow};

/// Where the board loop's events come from: the terminal, or a test's script.
pub(crate) trait BoardEvents {
    /// Wait up to `timeout` for an event; `true` when one is ready to read.
    fn poll(&mut self, timeout: Duration) -> io::Result<bool>;
    /// Read the next event, blocking until one arrives.
    fn read(&mut self) -> io::Result<Event>;
}

/// The terminal's own event queue.
pub(crate) struct TerminalEvents;

impl BoardEvents for TerminalEvents {
    fn poll(&mut self, timeout: Duration) -> io::Result<bool> {
        crossterm::event::poll(timeout)
    }

    fn read(&mut self) -> io::Result<Event> {
        crossterm::event::read()
    }
}

type CopyText = dyn FnMut(&str) -> bool;

/// Where copied text goes: the terminal's clipboard, but for tests.
#[derive(Clone)]
pub(crate) struct Clipboard(Rc<RefCell<CopyText>>);

impl Clipboard {
    fn new(copy: impl FnMut(&str) -> bool + 'static) -> Self {
        Self(Rc::new(RefCell::new(copy)))
    }

    /// Whether the terminal was given `text`.
    pub(crate) fn copy(&self, text: &str) -> bool {
        (self.0.borrow_mut())(text)
    }
}

impl std::fmt::Debug for Clipboard {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("Clipboard")
    }
}

/// What a board session reads from its environment once, at the start.
#[derive(Debug, Clone)]
pub(crate) struct SessionEnv {
    /// Who opened the board: the owner, or the agent that `TSK_AGENT` names.
    pub(crate) actor: String,
    pub(crate) host_kind: HostKind,
    pub(crate) rex_here: dispatch::rex::RexHere,
    /// The Herdr workspace and pane the board is in.
    pub(crate) herdr_here: dispatch::HerdrHere,
    /// `TSK_NO_UPDATE_CHECK`: the session never polls the release check.
    pub(crate) update_opt_out: bool,
    /// Wakes the session's loop when work its hosts run off the event loop lands.
    pub(crate) waker: WorkerWaker,
    /// Opens an artifact in the system's own app.
    pub(crate) opener: Opener,
    pub(crate) clipboard: Clipboard,
    /// The way to the machines that joined the board, kept for the session with its open links.
    pub(crate) router: ExecutionRouter,
}

impl SessionEnv {
    pub(crate) fn detect() -> Self {
        Self {
            actor: crate::domain::actor_from_env(),
            host_kind: HostKind::detect(),
            rex_here: HostKind::rex_here(),
            herdr_here: HostKind::herdr_here(),
            update_opt_out: crate::update::opt_out(),
            waker: WorkerWaker::none(),
            // A unit test that forgets to pass its own opener launches nothing.
            opener: if cfg!(test) {
                Opener::new(|_| Ok(()))
            } else {
                Opener::system()
            },
            clipboard: Clipboard::new(crate::ui::text_select::copy_to_clipboard),
            router: ExecutionRouter::default(),
        }
    }

    /// The same, with the runners that are connected to the board `store` within reach.
    pub(crate) fn reaching_runners(mut self, store: &dyn BoardBackend) -> Self {
        if let Some(here) = store.local_store() {
            self.router = dispatch::exec::home_router(here.path(), self.is_owner());
        }
        self
    }

    /// An agent that opens a board is still no owner.
    fn is_owner(&self) -> bool {
        self.actor == crate::domain::OWNER
    }

    /// The real dispatch host for a board: launchers live beside the board's own store.
    pub(crate) fn dispatch_host(&self, store: &TaskStore) -> SystemDispatchHost {
        SystemDispatchHost::in_state_dir(store.path())
            .on(self.host_kind)
            .in_rex(self.rex_here.clone())
            .in_herdr(self.herdr_here.clone())
            .waking(self.waker.clone())
            // Its workers wait; the event loop never does.
            .routing(self.router.clone().at_once())
    }
}

/// Whether the loop goes round again.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Step {
    Continue,
    Quit,
}

/// What the loop steps: one board, or the boards of several Homes.
pub(crate) trait Turns {
    /// One turn of the loop: background work, a paint when due, then one event or an idle
    /// tick.
    fn step<B, W, E>(
        &mut self,
        terminal: &mut Terminal<B>,
        input: &mut TerminalInputGuard<W>,
        events: &mut E,
    ) -> io::Result<Step>
    where
        B: Backend<Error = io::Error>,
        W: Write,
        E: BoardEvents;
}

/// The last frame painted: its hit map, and the size and render generation it was painted at.
#[derive(Debug, Default)]
struct PaintedFrame {
    hits: QueueHitMap,
    key: Option<(Rect, u64)>,
    /// Painted rows, captured only while a press, drag, or selection is live, and handed to
    /// the gesture as soon as the paint is done.
    rows: Vec<FrameRow>,
}

impl PaintedFrame {
    /// The painted hit map when it still describes the model at `area` and `render_gen`.
    fn live_hits(&self, area: Rect, render_gen: u64) -> Option<&QueueHitMap> {
        (self.key == Some((area, render_gen))).then_some(&self.hits)
    }
}

/// What a press on the list of all Homes was on: the row, and the task that is open beside it.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct Pressed {
    row: Option<QueueHitTarget>,
    beside: Option<uuid::Uuid>,
}

impl Pressed {
    fn at(model: &BoardModel, hits: &QueueHitMap, pos: Position) -> Self {
        Self {
            row: home_target_at(hits, pos),
            beside: model.cursor_row(),
        }
    }
}

/// One board session: where its tasks are, its state, the view model, and the loop's own bookkeeping.
pub(crate) struct BoardSession<S = LocalBoardBackend> {
    pub(crate) store: S,
    pub(crate) domain: DomainState,
    pub(crate) model: BoardModel,
    quick_capture: bool,
    env: SessionEnv,
    save_recovery: SaveRecovery<DomainState>,
    store_watch: StoreWatch,
    frame: PaintedFrame,
    // Left Down is deferred until Up (or abandoned when a text drag grows): firing the click
    // on Down made every board-row drag also peek/toggle.
    drag_gesture: crate::ui::text_select::DragSelectGesture,
    scrollbar_drag: bool,
    reflow_click: ReflowRowClick,
    // A non-resize event that arrived during a resize debounce window; handled after one
    // settled-size paint so a key typed mid-drag is not dropped.
    pending_event: Option<Event>,
    /// The terminal's size, read at the start and on every resize or redraw request.
    area: Rect,
    /// The next frame must paint.
    dirty: bool,
    /// Moves whenever the model may have changed since the last paint; a painted hit map is
    /// reused for a click only while it still matches.
    render_gen: u64,
    /// When the soonest painted age label next reads differently.
    age_repaint_at: Option<Instant>,
    /// What was asked for on the list of all Homes, for whoever has their boards.
    asked: Vec<(BoardDispatchRoute, BoardIntent)>,
    /// What was under the pointer there as the button went down.
    pressed: Option<Pressed>,
    /// Where background work says it landed.
    hub: Rc<WorkerHub>,
    /// Frames painted, for tests and benches.
    pub(crate) redraws: u64,
}

impl<S: BoardBackend> BoardSession<S> {
    pub(crate) fn new(
        store: S,
        domain: DomainState,
        model: BoardModel,
        quick_capture: bool,
        env: SessionEnv,
        area: Rect,
    ) -> Self {
        let hub = Rc::new(WorkerHub::new());
        Self::in_hub(hub, store, domain, model, quick_capture, env, area)
    }

    /// [`Self::new`], for a board whose background work says in `hub` that it landed.
    pub(crate) fn in_hub(
        hub: Rc<WorkerHub>,
        store: S,
        domain: DomainState,
        mut model: BoardModel,
        quick_capture: bool,
        mut env: SessionEnv,
        area: Rect,
    ) -> Self {
        env.waker = hub.waker();
        store.wake_through(hub.waker());
        attach(&mut model, &env, &store);
        let store_watch = if let Some(store) = store.local_store() {
            model.attach_linked_branches(LinkedBranches::new(env.router.clone(), hub.waker()));
            // `load_board` just read the store, so seed the watch from that snapshot: the first
            // idle tick must not immediately re-merge what is already loaded.
            StoreWatch::seeded(store)
        } else {
            // The terminal host here is none of the board's.
            env.host_kind = HostKind::Standalone;
            // A copy may have come since the board was opened.
            StoreWatch::new()
        };
        Self {
            store,
            domain,
            model,
            quick_capture,
            env,
            save_recovery: SaveRecovery::new(),
            store_watch,
            frame: PaintedFrame::default(),
            drag_gesture: crate::ui::text_select::DragSelectGesture::new(),
            scrollbar_drag: false,
            reflow_click: ReflowRowClick::default(),
            pending_event: None,
            area,
            dirty: true,
            render_gen: 0,
            age_repaint_at: None,
            asked: Vec::new(),
            pressed: None,
            hub,
            redraws: 0,
        }
    }

    /// Send copied text somewhere other than the terminal's clipboard (tests).
    #[cfg(test)]
    pub(crate) fn with_clipboard(mut self, clipboard: impl FnMut(&str) -> bool + 'static) -> Self {
        self.set_clipboard(clipboard);
        self
    }

    /// The same, on a session that somebody else has.
    #[cfg(test)]
    pub(crate) fn set_clipboard(&mut self, clipboard: impl FnMut(&str) -> bool + 'static) {
        self.env.clipboard = Clipboard::new(clipboard);
    }

    /// Have `intent` done as if a key or a click had asked for it.
    #[cfg(test)]
    pub(crate) fn dispatch(&mut self, route: BoardDispatchRoute, intent: BoardIntent) {
        assert!(!self.run(route, intent).expect("dispatched"));
    }

    /// Have `intent` done on this board. Returns whether that ends the session.
    pub(crate) fn run(
        &mut self,
        route: BoardDispatchRoute,
        intent: BoardIntent,
    ) -> io::Result<bool> {
        let quit = self.scoped(|it| it.dispatch_now(route, intent));
        self.mark_dirty();
        quit
    }

    fn dispatch_now(&mut self, route: BoardDispatchRoute, intent: BoardIntent) -> io::Result<bool> {
        dispatch_board_intent_in(
            &self.env,
            &self.store,
            &mut self.domain,
            &mut self.model,
            route,
            intent,
            &mut self.save_recovery,
            self.quick_capture,
        )
    }

    /// Do what a key or a click asked for. On the list of all Homes nothing is done here: it may be for
    /// another one, which [`Self::take_asked`] leaves to whoever has them all.
    fn act(&mut self, route: BoardDispatchRoute, intent: BoardIntent) -> io::Result<bool> {
        if self.model.is_on_all() {
            self.asked.push((route, intent));
            return Ok(false);
        }
        self.dispatch_now(route, intent)
    }

    /// Have `intent` be asked for, as a key or a click on the list of all Homes does.
    #[cfg(test)]
    pub(crate) fn ask(&mut self, route: BoardDispatchRoute, intent: BoardIntent) {
        self.asked.push((route, intent));
    }

    pub(crate) fn take_asked(&mut self) -> Vec<(BoardDispatchRoute, BoardIntent)> {
        std::mem::take(&mut self.asked)
    }

    /// The first click of two, which the second one is compared with where the columns moved between.
    pub(super) fn take_first_click(&mut self) -> ReflowRowClick {
        std::mem::take(&mut self.reflow_click)
    }

    pub(super) fn set_first_click(&mut self, click: ReflowRowClick) {
        self.reflow_click = click;
    }

    /// Let go of what the mouse began and of a key that waits for its frame. The rows under it may be of a
    /// board that is closed by now, or this board does not show any more.
    pub(super) fn drop_input(&mut self) {
        self.drag_gesture.clear();
        self.scrollbar_drag = false;
        self.reflow_click.clear();
        self.pressed = None;
        self.pending_event = None;
        self.model.end_mouse_press();
        self.model.clear_text_selection();
    }

    /// Have `model` in the place of the one that shows. That one is given back.
    pub(crate) fn swap_model(&mut self, mut model: BoardModel) -> BoardModel {
        attach(&mut model, &self.env, &self.store);
        let last = std::mem::replace(&mut self.model, model);
        self.scoped(|it| {
            it.store.adopt_settings(&mut it.model);
            it.model.sync_from_domain(&it.domain);
        });
        self.shows_in(self.area);
        last
    }

    pub(super) fn mark_dirty(&mut self) {
        self.dirty = true;
        self.render_gen = self.render_gen.wrapping_add(1);
    }

    /// A left-button gesture is live, so the painted text must be kept for it. A press sets
    /// `last_drag_row` and only a release or a cancel clears it, so a frame painted while the
    /// button is held (with or without Drag events) keeps its rows for the copy on release.
    fn wants_rows(&self) -> bool {
        self.drag_gesture.last_drag_row().is_some() || self.model.text_selection().is_some()
    }

    /// Do `work` as this board: its paths are those of its own machine, and the owner goes by the name
    /// that they have there. Whatever reads or paints a board goes through here, as this thread may
    /// have several.
    pub(super) fn scoped<T>(&mut self, work: impl FnOnce(&mut Self) -> T) -> T {
        let elsewhere = self.store.local_store().is_none();
        let owner = self.store.owner_name();
        let work = || crate::scope::with_projects_elsewhere(elsewhere, || work(self));
        match owner {
            Some(owner) => crate::domain::with_owner_name(owner.0, work),
            None => work(),
        }
    }

    /// Keep up with the board while another one shows: no paint, and no event.
    pub(crate) fn follow(&mut self) {
        self.scoped(|it| {
            it.model.expire_ephemeral_message();
            it.model.expire_delete_notice();
            it.model.set_present(it.store.present());
            super::revalidate_board_from_store(
                &it.store,
                &mut it.domain,
                &mut it.model,
                &mut it.store_watch,
                &it.save_recovery,
            );
        });
    }

    /// Whether something here would be lost or out of sight: a draft, or a save that failed.
    pub(crate) fn has_unsaved_work(&self) -> bool {
        self.save_recovery.is_pending() || self.model.has_unsaved_work()
    }

    /// Begin anew with `domain` and `model`, as the board opened just now, or has none any more.
    pub(crate) fn begin_anew(&mut self, domain: DomainState, mut model: BoardModel) {
        attach(&mut model, &self.env, &self.store);
        self.domain = domain;
        self.model = model;
        self.save_recovery = SaveRecovery::new();
        self.store_watch = StoreWatch::new();
        self.shows_in(self.area);
    }

    /// This board shows from now on, in `area`. What was pressed or painted before is of another one.
    pub(crate) fn shows_in(&mut self, area: Rect) {
        self.area = area;
        self.frame = PaintedFrame::default();
        self.asked.clear();
        self.drop_input();
        self.mark_dirty();
    }

    pub(crate) fn area(&self) -> Rect {
        self.area
    }

    fn turn<B, W, E>(
        &mut self,
        terminal: &mut Terminal<B>,
        input: &mut TerminalInputGuard<W>,
        events: &mut E,
    ) -> io::Result<Step>
    where
        B: Backend<Error = io::Error>,
        W: Write,
        E: BoardEvents,
    {
        // Work off the event loop says when it lands; a turn with nothing landed paints nothing
        // for it, however much is still in flight.
        if !self.hub.drain().is_empty() {
            self.mark_dirty();
        }
        // Apply completed branch discovery and cleanup checks only on the board thread,
        // before painting. A board of another machine starts none of that work.
        if let Some(store) = self.store.local_store() {
            let host_kind = self.env.host_kind;
            board_background_step(
                store,
                &mut self.domain,
                &mut self.model,
                &mut self.save_recovery,
                host_kind,
                &mut self.env.dispatch_host(store),
                &mut |naming| drop(dispatch::spawn_agent_naming(host_kind, naming)),
            )?;
            // Whoever asked something of another machine says elsewhere how that went.
            for (env, reached) in self.env.router.take_reached() {
                self.model.note_env(Some(&env), reached);
            }
        }
        if self.model.quit_after_cleanup_due() {
            return Ok(Step::Quit);
        }
        // Settle, paint, then wait. The wait is only the Frame Scheduler's idle floor.
        let next = if self.pending_event.is_some() {
            let mut pending = self.pending_event.take();
            take_pending_after_paint(&mut pending, || self.paint(terminal))?.expect("pending event")
        } else {
            let merged_before = self.store_watch.merged();
            let autoscroll = self.drag_gesture.has_autoscroll();
            let capture_rows = self.wants_rows();
            let Self {
                store,
                domain,
                model,
                save_recovery,
                store_watch,
                frame,
                area,
                dirty,
                render_gen,
                age_repaint_at,
                redraws,
                ..
            } = self;
            let mut painted = false;
            let poll = board_idle_tick(
                model,
                |model: &BoardModel| {
                    // Take the request even when already dirty, so it does not linger.
                    let requested = model.take_repaint_request();
                    let ages_due = age_repaint_at.is_some_and(|at| Instant::now() >= at);
                    if !(*dirty || requested || ages_due) {
                        return Ok(());
                    }
                    paint_frame(terminal, model, frame, *area, *render_gen, capture_rows)?;
                    *age_repaint_at = crate::ui::render::take_age_change();
                    *dirty = false;
                    *redraws += 1;
                    painted = true;
                    Ok(())
                },
                |timeout| events.poll(timeout),
                store,
                domain,
                store_watch,
                save_recovery,
                autoscroll,
            )?;
            if painted {
                self.keep_rows_for_the_drag();
            }
            if self.store_watch.merged() != merged_before {
                // A merge from disk landed after the paint.
                self.mark_dirty();
            }
            if poll == FramePoll::Idle {
                if let Some(auto) = self.drag_gesture.autoscroll() {
                    tick_drag_autoscroll(&mut self.model, &self.drag_gesture, auto);
                    self.mark_dirty();
                }
                return Ok(Step::Continue);
            }
            events.read()?
        };
        // Bare pointer motion changes nothing: no paint, no size query, no routing.
        if let Event::Mouse(mouse) = &next {
            if mouse.kind == crossterm::event::MouseEventKind::Moved {
                return Ok(Step::Continue);
            }
        }
        self.reflow_click.observe(&next);
        if redraw_on_request(terminal, input, &next)? {
            self.area = super::terminal_area(terminal)?;
            self.mark_dirty();
            return Ok(Step::Continue);
        }
        let step = self.handle_event(next, terminal, events);
        // Whatever the event did, the next frame paints it. The generation moves only now,
        // so the click above could still reuse the frame it was aimed at.
        self.mark_dirty();
        step
    }

    /// Paint now, whatever is due: the settled frame after a resize burst.
    fn paint<B: Backend<Error = io::Error>>(
        &mut self,
        terminal: &mut Terminal<B>,
    ) -> io::Result<()> {
        let _ = self.model.take_repaint_request();
        let capture_rows = self.wants_rows();
        paint_frame(
            terminal,
            &self.model,
            &mut self.frame,
            self.area,
            self.render_gen,
            capture_rows,
        )?;
        self.age_repaint_at = crate::ui::render::take_age_change();
        self.dirty = false;
        self.redraws += 1;
        self.keep_rows_for_the_drag();
        Ok(())
    }

    /// Hand a frame painted while the button is held to the gesture: the rows under a drag are
    /// copied from it, on release and after they scroll away.
    fn keep_rows_for_the_drag(&mut self) {
        let rows = std::mem::take(&mut self.frame.rows);
        if !rows.is_empty() {
            self.drag_gesture.record_frame(rows, &self.frame.hits);
        }
    }

    fn handle_event<B, E>(
        &mut self,
        next: Event,
        terminal: &mut Terminal<B>,
        events: &mut E,
    ) -> io::Result<Step>
    where
        B: Backend<Error = io::Error>,
        E: BoardEvents,
    {
        if let Event::Resize(width, height) = next {
            self.area = Rect::new(0, 0, width, height);
        }
        sync_frame_presentation(self.area, &self.model);
        let area = self.area;
        let quick_capture = self.quick_capture;
        match next {
            Event::Key(key) if board_takes_key(&key) => {
                // The board's new Ctrl+Q routes do not change the capture popup's keys.
                // In particular, keep its existing Ctrl+C cancellation/exit routes intact.
                if quick_capture
                    && key.code == KeyCode::Char('q')
                    && key.modifiers == KeyModifiers::CONTROL
                {
                    return Ok(Step::Continue);
                }
                // A key while the mouse button is held abandons the deferred click so
                // Up does not fire a stale peek/select after the keyboard moved on.
                self.drag_gesture.clear();
                self.scrollbar_drag = false;
                let Some(RoutedBoardIntent {
                    intent,
                    target,
                    return_to_index,
                }) = board_key_intent(&mut self.model, area, key)
                else {
                    return Ok(Step::Continue);
                };
                if self.act(BoardDispatchRoute { area, target }, intent)? {
                    return Ok(Step::Quit);
                }
                if return_to_index
                    && self.act(
                        BoardDispatchRoute {
                            area,
                            target: BoardIntentTarget::Outer,
                        },
                        BoardIntent::StageLeft,
                    )?
                {
                    return Ok(Step::Quit);
                }
                Ok(Step::Continue)
            }
            Event::Mouse(mouse) => self.handle_mouse(mouse),
            Event::Paste(text) => {
                let Some(intent) = board_paste_intent(area, &mut self.model, &text) else {
                    return Ok(Step::Continue);
                };
                let target = if self.model.project_right_seat_focused() {
                    BoardIntentTarget::Focused
                } else {
                    BoardIntentTarget::Outer
                };
                if self.act(BoardDispatchRoute { area, target }, intent)? {
                    return Ok(Step::Quit);
                }
                Ok(Step::Continue)
            }
            Event::Resize(_, _) => {
                self.model.follow_cleanup_selection();
                // Dragging a pane edge fires a burst of resizes; wait them out so the next
                // paint rebuilds layout once at the settled size.
                let events = std::cell::RefCell::new(events);
                self.pending_event = scheduler::coalesce_resizes(
                    |timeout| events.borrow_mut().poll(timeout),
                    || events.borrow_mut().read(),
                )?;
                self.area = super::terminal_area(terminal)?;
                Ok(Step::Continue)
            }
            _ => Ok(Step::Continue),
        }
    }

    fn handle_mouse(&mut self, mouse: crossterm::event::MouseEvent) -> io::Result<Step> {
        // A left-button drag grows a text selection over the painted frame (highlight and
        // copy text come from the last painted frame), and release hands that text to the
        // clipboard. Clicks are deferred to Up so a drag does not also fire the Down-time
        // peek/select path.
        use crate::ui::text_select::{DragSelectOutcome, DragSelectPhase};
        use crossterm::event::{MouseButton, MouseEventKind};
        let area = self.area;
        let quick_capture = self.quick_capture;
        let Self {
            store,
            domain,
            model,
            env,
            save_recovery,
            frame,
            drag_gesture,
            scrollbar_drag,
            reflow_click,
            render_gen,
            pressed,
            ..
        } = self;
        let frame_hits = &frame.hits;
        let continuing_row = reflow_click.target(model, area, mouse).is_some();
        let task_focus_candidate = wide_mouse_focus_intent(model, frame_hits, area, mouse);
        let (quit, mode, scrollbar) = board_scrollbar_mouse_route(
            area,
            model,
            frame_hits,
            reflow_click,
            mouse,
            scrollbar_drag,
            |model, focus| {
                handle_board_intent_in(
                    env,
                    store,
                    domain,
                    model,
                    focus,
                    save_recovery,
                    quick_capture,
                )
            },
        )?;
        if quit {
            return Ok(Step::Quit);
        }
        match scrollbar {
            ScrollbarMouse::Miss => {}
            ScrollbarMouse::Intent(intent) => {
                reflow_click.clear();
                drag_gesture.clear();
                let target = mouse_intent_target(model, area, mouse, frame_hits, &intent);
                if self.act(BoardDispatchRoute { area, target }, intent)? {
                    return Ok(Step::Quit);
                }
                return Ok(Step::Continue);
            }
            ScrollbarMouse::Consumed => {
                reflow_click.clear();
                drag_gesture.clear();
                return Ok(Step::Continue);
            }
        }
        let mut click = mouse;
        match mouse.kind {
            MouseEventKind::Drag(MouseButton::Left) => {
                let pos = clamp_position_to_area(
                    Position::new(mouse.column, mouse.row),
                    focused_mouse_area(model, area),
                );
                model.drag_text_selection(pos);
                if model.text_selection().is_none() {
                    drag_gesture.clear();
                    return Ok(Step::Continue);
                }
                let _ = drag_gesture.handle(DragSelectPhase::Move, pos, model.text_selection());
                drag_gesture.update_autoscroll(
                    pos.y,
                    drag_content_area(model, area),
                    model.text_selection().is_some_and(|s| s.has_area()),
                );
                return Ok(Step::Continue);
            }
            MouseEventKind::Up(MouseButton::Left) => {
                let pos = if model.text_selection().is_some() {
                    clamp_position_to_area(
                        Position::new(mouse.column, mouse.row),
                        focused_mouse_area(model, area),
                    )
                } else {
                    Position::new(mouse.column, mouse.row)
                };
                // Some hosts omit Drag and only move between Down and Up. Grow the selection
                // from the press cell before clearing it so copy still works there (and peek
                // is not fired instead).
                if model.text_selection().is_none() {
                    model.drag_text_selection(pos);
                }
                model.end_mouse_press();
                match drag_gesture.handle(DragSelectPhase::Release, pos, model.text_selection()) {
                    DragSelectOutcome::Copy => {
                        let mut copy = |text: &str| env.clipboard.copy(text);
                        copy_drag_selection(model, drag_gesture, &frame.hits, &mut copy);
                        return Ok(Step::Continue);
                    }
                    DragSelectOutcome::Click(down) => {
                        model.clear_text_selection();
                        // A board changed while the button was down, and something else is there now.
                        // On the list of all Homes that may be the task of another one.
                        let now = Pressed::at(model, frame_hits, down);
                        if model.is_on_all() && pressed.take() != Some(now) {
                            reflow_click.clear();
                            return Ok(Step::Continue);
                        }
                        click = crossterm::event::MouseEvent {
                            kind: MouseEventKind::Down(MouseButton::Left),
                            column: down.x,
                            row: down.y,
                            modifiers: mouse.modifiers,
                        };
                    }
                    DragSelectOutcome::Continue => return Ok(Step::Continue),
                }
            }
            MouseEventKind::Down(MouseButton::Left) => {
                // Anchor a would-be selection and stash the Down for Up; do not map the click
                // yet. A wide board-row click remains live while task-focused, every other
                // press belongs to the focused side.
                //
                // INVARIANT: this Down-time gate and the Up-time dispatch
                // (`board_mouse_click_intent_after_focus` → `board_mouse_intent` →
                // `map_responsive_board_mouse`) are two calls of the same mapper over the
                // same model and hit map, and no intent runs between them. They must agree: a
                // press survives the gate below if and only if the release route maps it to a
                // dispatchable intent. If either the gate (`press_survives_off_focus`) or the
                // mapper's wide routing changes, both sides must change together.
                let pos = Position::new(mouse.column, mouse.row);
                let responsive_intent = map_responsive_board_mouse(model, frame_hits, area, mouse);
                let focused = press_on_focused_surface(model, frame_hits, area, pos);
                if !focused
                    && !continuing_row
                    && !super::press_survives_off_focus(
                        responsive_intent.as_ref(),
                        mode,
                        task_focus_candidate.as_ref(),
                    )
                {
                    model.end_mouse_press();
                    drag_gesture.clear();
                    return Ok(Step::Continue);
                }
                if focused {
                    model.begin_mouse_press(pos, frame_hits);
                } else {
                    model.end_mouse_press();
                }
                *pressed = Some(Pressed::at(model, frame_hits, pos));
                let _ = drag_gesture.handle(DragSelectPhase::Press, pos, None);
                // The frame painted before this press kept no rows. The next one does, before
                // any drag is read: a press alone changes no row.
                return Ok(Step::Continue);
            }
            _ => {}
        }
        let live_hits = frame.live_hits(area, *render_gen);
        let (quit, intent) = board_mouse_click_intent_after_focus(
            area,
            model,
            frame_hits,
            live_hits,
            reflow_click,
            click,
            |model, focus| {
                handle_board_intent_in(
                    env,
                    store,
                    domain,
                    model,
                    focus,
                    save_recovery,
                    quick_capture,
                )
            },
        )?;
        if quit {
            return Ok(Step::Quit);
        }
        let Some(intent) = intent else {
            return Ok(Step::Continue);
        };
        let target = mouse_intent_target(model, area, click, frame_hits, &intent);
        if self.act(BoardDispatchRoute { area, target }, intent)? {
            return Ok(Step::Quit);
        }
        Ok(Step::Continue)
    }
}

impl BoardSession<RemoteBoardBackend> {
    /// Take back the `entry` of the history at Home, if it is still the last one there.
    pub(super) fn undo_only(&mut self, entry: &str) -> Result<String, Failure> {
        self.scoped(|it| {
            it.model.clear_marks();
            let undone = it.store.undo_only(&mut it.domain, entry);
            if undone.is_ok() {
                it.model.sync_from_domain(&it.domain);
            }
            it.mark_dirty();
            undone
        })
    }

    /// Whether a save failed here, and waits for somebody to say what to do.
    pub(super) fn has_failed_save(&self) -> bool {
        self.save_recovery.is_pending()
    }
}

impl<S: BoardBackend> Turns for BoardSession<S> {
    fn step<B, W, E>(
        &mut self,
        terminal: &mut Terminal<B>,
        input: &mut TerminalInputGuard<W>,
        events: &mut E,
    ) -> io::Result<Step>
    where
        B: Backend<Error = io::Error>,
        W: Write,
        E: BoardEvents,
    {
        self.scoped(|it| it.turn(terminal, input, events))
    }
}

/// Have `model` be the one of a session in `env` over `store`.
fn attach(model: &mut BoardModel, env: &SessionEnv, store: &dyn BoardBackend) {
    if env.update_opt_out {
        model.set_update_check(None);
    }
    model.opened_by_the_owner(env.is_owner());
    model.attach_worker_waker(env.waker.clone());
    model.set_present(store.present());
}

/// Paint one board frame and keep what the loop reads back from it.
fn paint_frame<B: Backend<Error = io::Error>>(
    terminal: &mut Terminal<B>,
    model: &BoardModel,
    frame: &mut PaintedFrame,
    area: Rect,
    render_gen: u64,
    capture_rows: bool,
) -> io::Result<()> {
    sync_frame_presentation(area, model);
    // Scratch paints since the last frame noted ages too; only this frame's count.
    let _ = crate::ui::render::take_age_change();
    terminal.draw(|f| {
        frame.hits = draw_board(f, model);
        if capture_rows {
            frame.rows = frame_rows(f.buffer_mut());
        } else {
            frame.rows.clear();
        }
    })?;
    frame.key = Some((area, render_gen));
    Ok(())
}

#[cfg(test)]
mod tests {
    use std::cell::RefCell;
    use std::collections::VecDeque;
    use std::rc::Rc;
    use std::sync::atomic::{AtomicUsize, Ordering};
    use std::sync::{Arc, Mutex};

    use crossterm::event::{KeyEvent, MouseButton, MouseEvent, MouseEventKind};
    use ratatui_core::backend::TestBackend;

    use super::super::tests::NoCursorReplyBackend;
    use super::*;
    use crate::domain::{ProvenanceOrigin, TaskScope};
    use crate::ui::board::BoardInputMode;
    use crate::ui::mouse::enable_terminal_input_on;
    use crate::worker_hub::WorkerEvent;

    const THIS_REPO: &str = "/repos/app";

    /// Events a test scripts; an empty queue is an idle tick.
    #[derive(Default)]
    struct Script(VecDeque<Event>);

    impl BoardEvents for Script {
        fn poll(&mut self, _timeout: Duration) -> io::Result<bool> {
            Ok(!self.0.is_empty())
        }

        fn read(&mut self) -> io::Result<Event> {
            Ok(self.0.pop_front().expect("a scripted event"))
        }
    }

    struct Harness {
        session: BoardSession,
        terminal: Terminal<NoCursorReplyBackend>,
        input: TerminalInputGuard<Vec<u8>>,
        events: Script,
        copied: Rc<RefCell<Vec<String>>>,
        dir: std::path::PathBuf,
    }

    impl Drop for Harness {
        fn drop(&mut self) {
            let _ = std::fs::remove_dir_all(&self.dir);
        }
    }

    impl Harness {
        fn new(label: &str, titles: &[&str]) -> Self {
            Self::in_repo(label, titles, THIS_REPO)
        }

        /// A board opened in `repo`, its tasks filed under that project.
        fn in_repo(label: &str, titles: &[&str], repo: &str) -> Self {
            static SEQ: AtomicUsize = AtomicUsize::new(0);
            let dir = std::env::temp_dir().join(format!(
                "tsk-session-{label}-{}-{}",
                std::process::id(),
                SEQ.fetch_add(1, Ordering::Relaxed)
            ));
            std::fs::create_dir_all(&dir).expect("state dir");
            let store = TaskStore::new(&dir);
            let mut domain = DomainState::new();
            for title in titles {
                domain
                    .create(
                        *title,
                        None,
                        TaskScope::Project { path: repo.into() },
                        ProvenanceOrigin::Capture,
                        None,
                    )
                    .expect("task");
            }
            store.save(&domain).expect("save");
            let domain = store.load().expect("load");
            let model = BoardModel::from_domain(&domain, Some(std::path::PathBuf::from(repo)));
            let area = Rect::new(0, 0, 80, 24);
            let env = SessionEnv {
                update_opt_out: true,
                ..SessionEnv::detect()
            };
            let copied = Rc::new(RefCell::new(Vec::new()));
            let sink = Rc::clone(&copied);
            let session = BoardSession::new(store, domain, model, false, env, area).with_clipboard(
                move |text| {
                    sink.borrow_mut().push(text.to_string());
                    true
                },
            );
            Self {
                session,
                terminal: Terminal::new(NoCursorReplyBackend(TestBackend::new(
                    area.width,
                    area.height,
                )))
                .expect("tty"),
                input: enable_terminal_input_on(Vec::new(), false).expect("input"),
                events: Script::default(),
                copied,
                dir,
            }
        }

        fn step(&mut self) -> Step {
            self.session
                .step(&mut self.terminal, &mut self.input, &mut self.events)
                .expect("step")
        }

        /// Feed one event and run until it is handled and its frame painted.
        fn send(&mut self, event: Event) {
            self.events.0.push_back(event);
            assert_eq!(self.step(), Step::Continue, "handles the event");
            assert_eq!(self.step(), Step::Continue, "paints it");
        }

        fn mouse(&mut self, kind: MouseEventKind, column: u16, row: u16) {
            self.send(Event::Mouse(MouseEvent {
                kind,
                column,
                row,
                modifiers: KeyModifiers::NONE,
            }));
        }

        fn rows(&self) -> Vec<String> {
            frame_rows(self.terminal.backend().0.buffer())
                .iter()
                .map(|row| row.text().to_string())
                .collect()
        }

        /// Screen cell where `text` starts.
        fn find(&self, text: &str) -> Position {
            self.rows()
                .iter()
                .enumerate()
                .find_map(|(y, row)| {
                    row.find(text).map(|byte| {
                        let x = row[..byte].chars().count();
                        Position::new(x as u16, y as u16)
                    })
                })
                .unwrap_or_else(|| panic!("{text:?} on screen:\n{}", self.rows().join("\n")))
        }
    }

    const PR: &str = "https://example.com/pull/42";
    const SHOT: &str = if cfg!(windows) {
        r"C:\tmp\shot.png"
    } else {
        "/tmp/shot.png"
    };

    /// A one-task board at `width` whose task has a labeled URL and an unlabeled path, and
    /// what its opener was asked to open.
    fn artifact_board(label: &str, width: u16) -> (Harness, Arc<Mutex<Vec<String>>>) {
        let mut h = Harness::new(label, &["ship it"]);
        let id = h.session.domain.tasks()[0].id;
        for (target, name) in [(PR, Some("PR #42")), (SHOT, None)] {
            h.session
                .domain
                .add_artifact(id, target, name, 0, "claude")
                .expect("artifact");
        }
        h.session.store.save(&h.session.domain).expect("save");
        h.session.model.sync_from_domain(&h.session.domain);
        let opened = Arc::new(Mutex::new(Vec::new()));
        let sink = Arc::clone(&opened);
        h.session.env.opener = Opener::new(move |target| {
            sink.lock().expect("sink").push(target.to_string());
            Ok(())
        });
        h.terminal.backend_mut().0.resize(width, 30);
        h.events.0.push_back(Event::Resize(width, 30));
        h.step();
        h.step();
        (h, opened)
    }

    impl Harness {
        fn press(&mut self, code: KeyCode) {
            self.send(Event::Key(KeyEvent::new(code, KeyModifiers::NONE)));
        }

        fn click_text(&mut self, text: &str) {
            let at = self.find(text);
            self.mouse(MouseEventKind::Down(MouseButton::Left), at.x + 1, at.y);
            self.mouse(MouseEventKind::Up(MouseButton::Left), at.x + 1, at.y);
        }
    }

    /// Take what was opened since the last call.
    fn taken(opened: &Mutex<Vec<String>>) -> Vec<String> {
        std::mem::take(&mut *opened.lock().expect("opened"))
    }

    /// The board still holds every task: a key that saves writes the store back instead of
    /// ending the board, and never puts an empty one beside `tsk.json.1`.
    #[test]
    fn a_store_file_removed_under_an_open_board_is_written_back_by_the_next_save() {
        let mut h = Harness::new("store-removed", &["first", "second"]);
        h.session.store.save(&h.session.domain).expect("save");
        let live = h.dir.join("tsk.json");
        assert!(h.dir.join("tsk.json.1").exists());
        std::fs::remove_file(&live).expect("remove");
        h.step();
        assert!(!live.exists(), "looking writes nothing");

        h.press(KeyCode::Char('+'));
        for letter in "third".chars() {
            h.press(KeyCode::Char(letter));
        }
        h.press(KeyCode::Enter);
        let saved = h.session.store.load().expect("the store is back");
        let mut titles: Vec<_> = saved.tasks().iter().map(|task| &*task.title).collect();
        titles.sort_unstable();
        assert_eq!(titles, ["first", "second", "third"]);
    }

    #[test]
    fn o_and_a_click_open_the_artifact_on_a_narrow_page() {
        let (mut h, opened) = artifact_board("artifacts-narrow", 80);
        let saved = std::fs::read(h.dir.join("tsk.json")).expect("store");
        // Bare `o` means nothing on the board itself.
        h.press(KeyCode::Char('o'));
        h.press(KeyCode::Enter);
        h.find("ARTIFACTS · 2");
        assert!(!h.rows().join("\n").contains("o open"));
        h.press(KeyCode::Char('o'));
        assert_eq!(taken(&opened), [""; 0], "nothing is selected yet");
        h.find("tab to an artifact, then o opens it");

        h.press(KeyCode::Tab);
        h.find("▸ ◆ PR #42   https://example.com/pull/42");
        h.find("o open");
        h.press(KeyCode::Char('o'));
        assert_eq!(taken(&opened), [PR]);
        h.press(KeyCode::Tab);
        h.press(KeyCode::Char('o'));
        assert_eq!(taken(&opened), [SHOT]);
        h.press(KeyCode::BackTab);
        // The footer's own `o open` is the key, not `ctrl+o inbox`.
        h.click_text("o open");
        assert_eq!(taken(&opened), [PR]);
        h.click_text(SHOT);
        assert_eq!(taken(&opened), [SHOT], "a click opens the row under it");
        h.find(&format!("▸ ◆ {SHOT}"));
        assert_eq!(
            std::fs::read(h.dir.join("tsk.json")).expect("store"),
            saved,
            "opening saves nothing"
        );
    }

    #[test]
    fn a_refused_open_says_why_on_the_status_row_without_control_characters() {
        let (mut h, _) = artifact_board("artifacts-refused", 80);
        h.session.env.opener = Opener::new(|_| Err("no display to open \u{1b}[2J on".into()));
        h.press(KeyCode::Enter);
        h.press(KeyCode::Tab);
        h.press(KeyCode::Char('o'));
        h.find("no display to open");
        assert!(!h.rows().join("\n").contains('\u{1b}'));
        h.find("ARTIFACTS · 2");
    }

    /// `o` and a click on a file that is on another machine say so and open nothing, a URL from
    /// there opens, and once this board is that machine the file does too.
    #[test]
    fn a_file_on_another_environment_is_refused_on_the_board() {
        let (mut h, opened) = artifact_board("artifacts-foreign", 80);
        let live = h.dir.join("tsk.json");
        let text = std::fs::read_to_string(&live).expect("store");
        let mut document: serde_json::Value = serde_json::from_str(&text).expect("json");
        for artifact in document["tasks"][0]["artifacts"]
            .as_array_mut()
            .expect("two")
        {
            artifact["env"] = "devbox-664a1c4a".into();
        }
        std::fs::write(&live, document.to_string()).expect("write");
        h.session.domain = h.session.store.load().expect("load");
        h.session.model.sync_from_domain(&h.session.domain);

        h.press(KeyCode::Enter);
        h.press(KeyCode::Tab);
        h.press(KeyCode::Char('o'));
        assert_eq!(taken(&opened), [PR]);
        h.press(KeyCode::Tab);
        h.press(KeyCode::Char('o'));
        h.find("the file is on environment");
        h.click_text(SHOT);
        assert_eq!(taken(&opened), [""; 0]);
        assert!(!h.dir.join("machine-id").exists(), "asking creates no id");

        std::fs::write(h.dir.join("machine-id"), "devbox-664a1c4a\n").expect("id");
        h.press(KeyCode::Char('o'));
        assert_eq!(taken(&opened), [SHOT]);
    }

    #[test]
    fn every_wrapped_row_of_a_long_artifact_opens_it_whole() {
        let (mut h, opened) = artifact_board("artifacts-wrapped", 80);
        let long = format!("https://example.com/{}/tail-end", "segment/".repeat(20));
        let id = h.session.domain.tasks()[0].id;
        h.session
            .domain
            .add_artifact(id, &long, None, 0, "you")
            .expect("artifact");
        h.session.store.save(&h.session.domain).expect("save");
        h.session.model.sync_from_domain(&h.session.domain);
        h.press(KeyCode::Enter);
        h.click_text("tail-end");
        assert_eq!(taken(&opened), [long]);
    }

    #[test]
    fn opening_an_artifact_disarms_a_delete_waiting_for_its_second_press() {
        for click in [false, true] {
            let (mut h, opened) = artifact_board("artifacts-delete", 80);
            let id = h.session.domain.tasks()[0].id;
            h.press(KeyCode::Enter);
            h.press(KeyCode::Tab);
            let delete = Event::Key(KeyEvent::new(KeyCode::Char('x'), KeyModifiers::CONTROL));
            h.send(delete.clone());
            if click {
                h.click_text(PR);
            } else {
                h.press(KeyCode::Char('o'));
            }
            assert_eq!(taken(&opened), [PR]);
            h.send(delete.clone());
            let live = |h: &Harness| !h.session.domain.get(id).expect("task").soft_deleted;
            assert!(live(&h), "the second press only arms again, click: {click}");
            h.send(delete);
            assert!(!live(&h), "two presses in a row still delete");
        }
    }

    #[test]
    fn o_after_another_process_removes_an_artifact_never_opens_a_different_one() {
        for (tabs, then_opens) in [(1, None), (2, Some(SHOT))] {
            let (mut h, opened) = artifact_board("artifacts-refresh", 80);
            h.press(KeyCode::Enter);
            for _ in 0..tabs {
                h.press(KeyCode::Tab);
            }
            let writer = TaskStore::new(&h.dir);
            let mut written = writer.load().expect("load");
            let id = written.tasks()[0].id;
            written.remove_artifact(id, 1, "claude").expect("remove");
            writer.save(&written).expect("save");
            h.step();
            h.step();
            h.find("ARTIFACTS · 1");
            h.press(KeyCode::Char('o'));
            assert_eq!(taken(&opened), Vec::from_iter(then_opens), "{tabs} tabs");
        }
    }

    #[test]
    fn o_and_a_click_open_the_artifact_in_the_wide_split_and_rail() {
        let (mut h, opened) = artifact_board("artifacts-wide", 130);
        h.press(KeyCode::Right);
        assert_eq!(
            h.session.model.wide_stage(),
            crate::ui::tier::WideStage::Split
        );
        h.find("ARTIFACTS · 2");
        // The board column has the focus: the click hands it to the task and opens the row.
        h.click_text(PR);
        assert_eq!(taken(&opened), [PR]);
        assert_eq!(
            h.session.model.focused_surface(),
            crate::ui::tier::FocusedSurface::Task
        );
        assert_eq!(
            h.session.model.wide_stage(),
            crate::ui::tier::WideStage::Rail
        );
        h.press(KeyCode::Tab);
        h.press(KeyCode::Char('o'));
        assert_eq!(taken(&opened), [SHOT]);
        h.click_text(PR);
        assert_eq!(taken(&opened), [PR]);
    }

    #[test]
    fn o_and_a_click_open_the_artifact_in_the_project_preview() {
        let (mut h, opened) = artifact_board("artifacts-preview", 150);
        h.press(KeyCode::Char('3'));
        h.press(KeyCode::Right);
        h.press(KeyCode::Right);
        assert!(h.session.model.project_right_seat_focused());
        h.press(KeyCode::Enter);
        h.find("ARTIFACTS · 2");
        h.press(KeyCode::Tab);
        h.press(KeyCode::Char('o'));
        assert_eq!(taken(&opened), [PR]);
        h.click_text(SHOT);
        assert_eq!(taken(&opened), [SHOT]);
        h.session.env.opener = Opener::new(|_| Err("no opener here".into()));
        h.press(KeyCode::Char('o'));
        h.find("no opener here");
    }

    const TITLES: [&str; 6] = [
        "copy alpha",
        "copy bravo",
        "copy charlie",
        "copy delta",
        "copy echo",
        "copy foxtrot",
    ];

    #[test]
    fn an_idle_board_paints_once_and_then_never_again() {
        let mut h = Harness::new("idle", &TITLES);
        assert_eq!(h.step(), Step::Continue);
        assert_eq!(h.session.redraws, 1, "the first frame paints");
        for _ in 0..50 {
            assert_eq!(h.step(), Step::Continue);
        }
        assert_eq!(h.session.redraws, 1, "idle ticks paint nothing");

        h.send(Event::Key(KeyEvent::new(KeyCode::Down, KeyModifiers::NONE)));
        assert_eq!(h.session.redraws, 2, "a key paints its frame once");
        for _ in 0..10 {
            h.step();
        }
        assert_eq!(h.session.redraws, 2);
    }

    #[test]
    fn work_outside_an_event_still_paints_once() {
        let mut h = Harness::new("background", &TITLES);
        h.step();
        assert_eq!(h.session.redraws, 1);

        // Another process writes the store: the idle tick merges it and the next frame shows it.
        let writer = TaskStore::new(&h.dir);
        let mut written = writer.load().expect("load");
        written
            .create(
                "from another process",
                None,
                TaskScope::Project {
                    path: THIS_REPO.into(),
                },
                ProvenanceOrigin::Capture,
                None,
            )
            .expect("task");
        writer.save(&written).expect("save");
        h.step();
        h.step();
        assert_eq!(h.session.redraws, 2, "the merge paints once");
        h.find("from another process");

        // A notice that expires on its own takes itself down.
        h.session
            .model
            .set_ephemeral_message("brief notice", Duration::ZERO);
        h.step();
        assert_eq!(h.session.redraws, 3, "the expiry paints once");
        assert!(!h.rows().join("\n").contains("brief notice"));
        for _ in 0..10 {
            h.step();
        }
        assert_eq!(h.session.redraws, 3);
    }

    #[test]
    fn a_key_typed_during_a_resize_burst_lands_after_the_settled_paint() {
        let mut h = Harness::new("resize", &TITLES);
        h.step();
        let selected = h.session.model.selected_id();
        h.terminal.backend_mut().0.resize(100, 30);
        h.events.0.extend([
            Event::Resize(90, 28),
            Event::Resize(100, 30),
            Event::Key(KeyEvent::new(KeyCode::Down, KeyModifiers::NONE)),
        ]);
        h.step();
        assert_eq!(h.session.area, Rect::new(0, 0, 100, 30), "the settled size");
        assert_eq!(h.session.model.selected_id(), selected, "the key waits");
        let painted = h.session.redraws;
        h.step();
        assert_eq!(
            h.session.redraws,
            painted + 1,
            "the settled frame paints first"
        );
        assert_ne!(
            h.session.model.selected_id(),
            selected,
            "then the key lands"
        );
    }

    #[test]
    fn pointer_motion_paints_nothing() {
        let mut h = Harness::new("moved", &TITLES);
        h.step();
        assert_eq!(h.session.redraws, 1);
        let before = h.rows();
        for column in 0..40 {
            h.events.0.push_back(Event::Mouse(MouseEvent {
                kind: MouseEventKind::Moved,
                column,
                row: column % 20,
                modifiers: KeyModifiers::NONE,
            }));
        }
        for _ in 0..60 {
            h.step();
        }
        assert!(h.events.0.is_empty(), "every move was read");
        assert_eq!(h.session.redraws, 1, "motion never paints");
        assert_eq!(h.rows(), before);
    }

    #[test]
    fn a_left_drag_copies_exactly_the_text_on_screen() {
        let mut h = Harness::new("drag", &TITLES);
        h.step();
        let from = h.find("copy bravo");
        let delta = h.find("copy delta");
        let to = Position::new(delta.x + "copy delta".len() as u16 - 1, delta.y);
        h.mouse(MouseEventKind::Down(MouseButton::Left), from.x, from.y);
        h.mouse(MouseEventKind::Drag(MouseButton::Left), to.x, to.y);
        h.mouse(MouseEventKind::Up(MouseButton::Left), to.x, to.y);

        assert_eq!(
            *h.copied.borrow(),
            ["copy bravo\nT3 copy charlie\nT4 copy delta"],
            "from the press to the pointer, the rows between them whole"
        );
    }

    #[test]
    fn a_press_held_through_a_repaint_still_copies_on_release() {
        let mut h = Harness::new("held", &TITLES);
        h.step();
        let from = h.find("copy bravo");
        let delta = h.find("copy delta");
        let to = Position::new(delta.x + "copy delta".len() as u16 - 1, delta.y);
        // A host that sends no Drag: Down, a frame painted while the button is held, then Up.
        h.mouse(MouseEventKind::Down(MouseButton::Left), from.x, from.y);
        let redraws = h.session.redraws;
        h.session.model.request_repaint();
        h.step();
        assert_eq!(h.session.redraws, redraws + 1, "the held press repaints");
        h.mouse(MouseEventKind::Up(MouseButton::Left), to.x, to.y);

        assert_eq!(
            *h.copied.borrow(),
            ["copy bravo\nT3 copy charlie\nT4 copy delta"]
        );
    }

    impl Harness {
        /// The first task's page with `notes`, on a `width` by `height` board.
        fn page(label: &str, notes: &str, width: u16, height: u16) -> Self {
            let mut h = Self::new(label, &["the page"]);
            let task = h.session.domain.tasks()[0].clone();
            h.session
                .domain
                .edit(
                    task.id,
                    "the page",
                    Some(notes.into()),
                    task.scope.clone(),
                    None,
                )
                .expect("notes");
            h.session.store.save(&h.session.domain).expect("save");
            h.session.model.sync_from_domain(&h.session.domain);
            h.resize(width, height);
            h.press(KeyCode::Enter);
            h
        }

        fn resize(&mut self, width: u16, height: u16) {
            self.terminal.backend_mut().0.resize(width, height);
            self.events.0.push_back(Event::Resize(width, height));
            self.step();
            self.step();
        }

        /// Press at `from`, drag to `to`, let the edge scroll for `ticks`, and release there.
        fn drag(&mut self, from: Position, to: Position, ticks: usize) -> String {
            self.copied.borrow_mut().clear();
            self.mouse(MouseEventKind::Down(MouseButton::Left), from.x, from.y);
            self.mouse(MouseEventKind::Drag(MouseButton::Left), to.x, to.y);
            for _ in 0..ticks {
                self.step();
            }
            self.step();
            let highlighted = self.highlighted();
            self.mouse(MouseEventKind::Up(MouseButton::Left), to.x, to.y);
            let copied = self.copied.borrow().join("\n===\n");
            // The highlight is what gets copied. A drag that scrolled also copies what left the
            // screen, and the row its last tick brought in.
            if ticks == 0 {
                assert_eq!(copied, highlighted);
            } else {
                assert!(
                    copied.contains(&highlighted),
                    "highlighted:\n{highlighted}\ncopied:\n{copied}"
                );
            }
            copied
        }

        /// The text under the drag's highlight, row by row.
        fn highlighted(&self) -> String {
            let buffer = self.terminal.backend().0.buffer();
            let mut lines = Vec::new();
            for y in 0..buffer.area.height {
                let mut line = String::new();
                let mut covered = 0;
                for x in 0..buffer.area.width {
                    let cell = &buffer[(x, y)];
                    if covered > 0 {
                        covered -= 1;
                        continue;
                    }
                    if cell
                        .modifier
                        .contains(ratatui_core::style::Modifier::REVERSED)
                    {
                        line.push_str(cell.symbol());
                        covered = crate::ui::display_width(cell.symbol()).saturating_sub(1);
                    }
                }
                if !line.trim().is_empty() {
                    lines.push(line.trim().to_string());
                }
            }
            lines.join("\n")
        }
    }

    const REPEATS: &str = "alpha\n- check\nbeta\n- check\ngamma\n- check\ndelta";

    #[test]
    fn a_drag_over_repeated_lines_copies_every_one() {
        let mut h = Harness::page("repeats", REPEATS, 80, 24);
        let top = h.find("alpha");
        let at = |column: u16, line: u16| Position::new(column, top.y + line);
        let text =
            |from: usize, to: usize| REPEATS.lines().collect::<Vec<_>>()[from..=to].join("\n");
        assert_eq!(h.drag(at(2, 1), at(40, 5), 0), text(1, 5));
        assert_eq!(h.drag(at(40, 5), at(2, 0), 0), text(0, 5), "upward");
        assert_eq!(
            h.drag(at(40, 3), at(2, 0), 0),
            text(0, 3),
            "to a line it repeats"
        );
        assert_eq!(
            h.drag(at(4, 1), at(40, 5), 0),
            format!("check\n{}", text(2, 5)),
            "from the middle of a repeated line"
        );

        let neighbours = "first\nsame\nsame\nsame\nlast";
        let mut h = Harness::page("neighbours", neighbours, 80, 24);
        let top = h.find("first");
        let end = Position::new(40, top.y + 4);
        assert_eq!(h.drag(top, end, 0), neighbours, "one right after another");
    }

    #[test]
    fn a_drag_copies_wide_letters_and_accents_as_painted() {
        let notes = "ab\u{65e5}\u{672c}\u{8a9e}cd\ncafe\u{301} noe\u{308}l ok\n\u{2705} done";
        let mut h = Harness::page("wide-letters", notes, 80, 24);
        let top = h.find("ab");
        let mut cells = |line: u16, from: u16, to: u16| {
            h.drag(
                Position::new(top.x + from, top.y + line),
                Position::new(top.x + to, top.y + line),
                0,
            )
        };
        assert_eq!(cells(0, 0, 40), "ab\u{65e5}\u{672c}\u{8a9e}cd");
        assert_eq!(cells(0, 2, 5), "\u{65e5}\u{672c}", "two cells each");
        assert_eq!(
            cells(0, 3, 6),
            "\u{65e5}\u{672c}\u{8a9e}",
            "half a letter takes the letter"
        );
        assert_eq!(cells(0, 8, 40), "cd", "columns after wide letters line up");
        assert_eq!(
            cells(1, 0, 40),
            "cafe\u{301} noe\u{308}l ok",
            "accents stay"
        );
        assert_eq!(cells(1, 5, 8), "noe\u{308}l", "and take no column");
        assert_eq!(cells(2, 0, 40), "\u{2705} done");
    }

    /// The page scrolls under a held drag. What scrolled away is copied once, in order, though
    /// every third line reads the same.
    #[test]
    fn a_drag_that_scrolls_the_page_copies_every_line_it_passed() {
        let lines: Vec<String> = (0..60)
            .map(|line| match line % 3 {
                0 => "same".to_string(),
                _ => format!("line {line:02}"),
            })
            .collect();
        let mut h = Harness::page("scrolled", &lines.join("\n"), 80, 24);
        let from = h.find("line 04");
        let bottom = Position::new(40, 19);
        let copied = h.drag(from, bottom, 12);
        let expected = lines[4..4 + copied.lines().count()].join("\n");
        assert_eq!(copied, expected);
        assert!(copied.lines().count() > 20, "it scrolled: {copied}");

        // And back up from the middle of the page.
        let last = h
            .rows()
            .iter()
            .rposition(|row| row.contains("line "))
            .expect("a line") as u16;
        let end = h.rows()[last as usize].trim().to_string();
        let end = lines
            .iter()
            .position(|line| end.starts_with(line.as_str()))
            .expect("its line");
        let copied = h.drag(Position::new(40, last), Position::new(2, 3), 12);
        let count = copied.lines().count();
        assert_eq!(copied, lines[end + 1 - count..=end].join("\n"));
        assert!(count > 18, "it scrolled: {copied}");
    }

    /// The list pins its section header once it scrolls, which shifts every row down. Tasks
    /// that share a title are still copied once each.
    #[test]
    fn a_drag_that_scrolls_the_list_copies_each_same_named_task_once() {
        let titles: Vec<String> = (0..40).map(|task| format!("twin {}", task % 2)).collect();
        let titles: Vec<&str> = titles.iter().map(String::as_str).collect();
        let mut h = Harness::new("scrolled-list", &titles);
        h.step();
        let from = h.find("twin");
        let order: Vec<String> = {
            let model = &h.session.model;
            let ids = model.visible_ids();
            ids.iter()
                .filter_map(|id| h.session.domain.get(*id))
                .map(|task| {
                    format!(
                        "{} {}",
                        task.board_identifier().expect("numbered"),
                        task.title
                    )
                })
                .collect()
        };
        // From the third task down, past the sticky header, and to the end of the list.
        let copied = h.drag(Position::new(from.x, from.y + 2), Position::new(70, 20), 60);
        let copied: Vec<&str> = copied.lines().collect();
        assert!(
            order[2].ends_with(copied[0]),
            "{} is not {}",
            copied[0],
            order[2]
        );
        assert_eq!(copied[1..], order[3..]);
        // And from the last one back up, resting on the pinned header until the list is at its
        // top. The header is chrome: the first task is copied whole.
        let last = h
            .rows()
            .iter()
            .rposition(|row| row.contains("twin"))
            .expect("a task") as u16;
        let copied = h.drag(Position::new(70, last), Position::new(from.x, 3), 60);
        assert_eq!(copied.lines().collect::<Vec<_>>(), order);
        // Scrolled up and back down while held: only what is under the highlight.
        let last = Position::new(70, from.y + 9);
        h.copied.borrow_mut().clear();
        h.mouse(MouseEventKind::Down(MouseButton::Left), from.x, from.y + 1);
        h.mouse(MouseEventKind::Drag(MouseButton::Left), last.x, 20);
        for _ in 0..8 {
            h.step();
        }
        h.mouse(MouseEventKind::Drag(MouseButton::Left), last.x, 3);
        for _ in 0..12 {
            h.step();
        }
        h.mouse(MouseEventKind::Drag(MouseButton::Left), last.x, last.y);
        let highlighted = h.highlighted();
        h.mouse(MouseEventKind::Up(MouseButton::Left), last.x, last.y);
        assert_eq!(*h.copied.borrow(), [highlighted]);
        assert_eq!(h.copied.borrow()[0].lines().count(), 9);
    }

    /// Side by side, a drag down one column takes that column's rows alone.
    #[test]
    fn a_drag_in_the_wide_split_copies_its_own_column() {
        let mut h = Harness::page("columns", REPEATS, 80, 30);
        h.press(KeyCode::Esc);
        for title in ["second task", "third task", "fourth task"] {
            let scope = h.session.domain.tasks()[0].scope.clone();
            h.session
                .domain
                .create(title, None, scope, ProvenanceOrigin::Capture, None)
                .expect("task");
        }
        h.session.store.save(&h.session.domain).expect("save");
        h.session.model.sync_from_domain(&h.session.domain);
        h.resize(140, 30);

        // The board has the focus, its preview beside it.
        h.press(KeyCode::Right);
        let (task, notes) = (h.find("second task"), h.find("alpha"));
        assert_eq!(
            h.drag(task, Position::new(task.x + 10, task.y + 2), 0),
            "second task\nthird task\nfourth task"
        );
        // The page has it, the board's rows beside it.
        h.press(KeyCode::Right);
        let task = h.find("second task");
        assert!(task.x < h.find("alpha").x, "both columns are up");
        let start = h.find("alpha");
        assert_eq!(start.y, notes.y);
        assert_eq!(
            h.drag(start, Position::new(start.x + 40, start.y + 4), 0),
            "alpha\n- check\nbeta\n- check\ngamma"
        );
    }

    /// The Projects view beside a project's board: the drag copies the side with the focus.
    #[test]
    fn a_drag_in_the_projects_split_copies_its_own_column() {
        let mut h = Harness::new("projects-split", &TITLES);
        for project in ["/w/other-one", "/w/other-two"] {
            let scope = TaskScope::Project {
                path: project.into(),
            };
            h.session
                .domain
                .create("elsewhere", None, scope, ProvenanceOrigin::Capture, None)
                .expect("task");
        }
        h.session.store.save(&h.session.domain).expect("save");
        h.session.model.sync_from_domain(&h.session.domain);
        h.resize(150, 30);
        h.press(KeyCode::Char('3'));
        h.press(KeyCode::Right);
        assert!(!h.session.model.project_right_seat_focused());
        let (list, preview) = (h.find("other-one"), h.find("copy bravo"));
        assert!(list.x < preview.x, "both columns are up");
        let end = |at: Position| Position::new(preview.x + 30, at.y + 1);
        let copied = h.drag(list, end(list), 0);
        assert!(copied.starts_with("other-one"), "{copied}");
        assert!(
            copied.contains("other-two") && !copied.contains("copy "),
            "the list alone: {copied}"
        );

        h.press(KeyCode::Right);
        assert!(h.session.model.project_right_seat_focused());
        let task = h.find("copy bravo");
        assert_eq!(
            h.drag(task, Position::new(task.x + 30, task.y + 2), 0),
            "copy bravo\nT3 copy charlie\nT4 copy delta"
        );
        // Up and into the list's column: still the preview's rows alone.
        let copied = h.drag(
            Position::new(task.x + 8, task.y + 1),
            Position::new(2, task.y),
            0,
        );
        assert_eq!(copied, "T2 copy bravo\nT3 copy char");
    }

    impl Harness {
        fn ctrl(&mut self, letter: char) {
            self.send(Event::Key(KeyEvent::new(
                KeyCode::Char(letter),
                KeyModifiers::CONTROL,
            )));
        }

        fn save_edit(&mut self) {
            self.send(Event::Key(KeyEvent::new(
                KeyCode::Enter,
                KeyModifiers::SHIFT,
            )));
        }

        fn type_text(&mut self, text: &str) {
            for letter in text.chars() {
                self.press(KeyCode::Char(letter));
            }
        }

        fn screen(&self) -> String {
            self.rows().join("\n")
        }
    }

    /// Whatever has the keys, the board says the store cannot be read: no surface hides it.
    fn every_surface_shows_that_the_store_cannot_be_read(width: u16, height: u16) {
        const TROUBLE: &str = "can't read the task store: broken JSON at line 1 · nothing changed";
        type Keys = (&'static str, fn(&mut Harness));
        let surfaces: Vec<Keys> = vec![
            ("board", |_| {}),
            ("marks", |h| h.press(KeyCode::Char(' '))),
            ("quick add", |h| {
                h.press(KeyCode::Char('+'));
                h.type_text("draft");
            }),
            ("wrapped quick add", |h| {
                h.press(KeyCode::Char('+'));
                h.type_text(&"a title long enough to wrap onto more rows ".repeat(4));
            }),
            ("expanded quick add", |h| {
                h.press(KeyCode::Char('+'));
                h.type_text("draft");
                h.press(KeyCode::Tab);
            }),
            ("search", |h| {
                h.press(KeyCode::Char('/'));
                h.type_text("copy");
            }),
            // The palette types on the status row itself: the line is back when it closes.
            ("closed palette", |h| {
                h.press(KeyCode::Char(':'));
                h.press(KeyCode::Esc);
            }),
            ("help", |h| h.press(KeyCode::Char('?'))),
            ("project picker", |h| h.press(KeyCode::Char('p'))),
            ("project title", |h| {
                h.press(KeyCode::Char('p'));
                h.ctrl('e');
            }),
            ("filter picker", |h| h.press(KeyCode::Char('t'))),
            ("block card", |h| h.ctrl('b')),
            ("assignee picker", |h| h.press(KeyCode::Char('@'))),
            ("page", |h| h.press(KeyCode::Enter)),
            ("project preview", |h| {
                h.press(KeyCode::Char('3'));
                h.press(KeyCode::Right);
                h.press(KeyCode::Right);
                let wide = h.session.area.width >= 110;
                assert_eq!(h.session.model.project_right_seat_focused(), wide);
            }),
            ("title edit", |h| {
                h.press(KeyCode::Enter);
                h.ctrl('e');
            }),
        ];
        let mut hidden = Vec::new();
        let mut late: Vec<String> = Vec::new();
        for (name, open) in &surfaces {
            let mut h = Harness::new("trouble", &TITLES);
            h.resize(width, height);
            open(&mut h);
            h.session.model.set_store_trouble(Some(TROUBLE.into()));
            h.step();
            if !h
                .screen()
                .contains("can't read the task store: broken JSON")
            {
                hidden.push(format!("{name} at {width}x{height}\n{}", h.screen()));
            }
            h.session.model.set_store_trouble(None);
            h.step();
            assert!(!h.screen().contains("can't read"), "{name}: it clears");
            // A surface opened while the store is in trouble says it too.
            let mut h = Harness::new("trouble-first", &TITLES);
            h.resize(width, height);
            std::fs::write(h.dir.join("tsk.json"), "{").expect("tear the store");
            for _ in 0..3 {
                h.step();
            }
            open(&mut h);
            h.step();
            if !h.screen().contains("can't read the task store: broken") {
                late.push(format!("{name} at {width}x{height}"));
            }
        }
        // Every stop of the page's edit walk, and what Enter opens there.
        let mut modes = Vec::new();
        let mut check = |h: &mut Harness| {
            let mode = h.session.model.input_mode();
            if modes.contains(&mode) {
                return;
            }
            modes.push(mode);
            h.session.model.set_store_trouble(Some(TROUBLE.into()));
            h.step();
            if !h
                .screen()
                .contains("can't read the task store: broken JSON")
            {
                hidden.push(format!("{mode:?} at {width}x{height}\n{}", h.screen()));
            }
            h.session.model.set_store_trouble(None);
        };
        for stops in 0..11 {
            let mut h = Harness::page("trouble-edit", "notes", width, height);
            h.ctrl('e');
            for _ in 0..stops {
                h.press(KeyCode::Tab);
            }
            check(&mut h);
            h.press(KeyCode::Enter);
            check(&mut h);
        }
        for mode in [
            BoardInputMode::EditTitle,
            BoardInputMode::EditNotes,
            BoardInputMode::EditThread,
            BoardInputMode::EditDue,
            BoardInputMode::EditScope,
            BoardInputMode::EditAssignee,
            BoardInputMode::EditStep,
        ] {
            assert!(modes.contains(&mode), "{mode:?} was not reached: {modes:?}");
        }
        assert!(hidden.is_empty(), "hidden on:\n{}", hidden.join("\n\n"));
        assert!(late.is_empty(), "opened later, hidden on: {late:?}");
    }

    #[test]
    fn every_surface_shows_that_the_store_cannot_be_read_at_80x24() {
        every_surface_shows_that_the_store_cannot_be_read(80, 24);
    }

    #[test]
    fn every_surface_shows_that_the_store_cannot_be_read_at_62x30() {
        every_surface_shows_that_the_store_cannot_be_read(62, 30);
    }

    #[test]
    fn every_surface_shows_that_the_store_cannot_be_read_at_140x40() {
        every_surface_shows_that_the_store_cannot_be_read(140, 40);
    }

    impl Harness {
        /// Another process changes the page's task on disk. The board has not looked yet.
        fn elsewhere(&self, change: impl FnOnce(&mut DomainState, uuid::Uuid)) {
            let id = self.session.domain.tasks()[0].id;
            let store = TaskStore::new(&self.dir);
            let mut other = store.load().expect("load");
            change(&mut other, id);
            store.reload_merge_save(&mut other).expect("save elsewhere");
        }

        /// The page's task as it is on disk.
        fn stored(&self) -> crate::domain::Task {
            let id = self.session.domain.tasks()[0].id;
            let disk = self.session.store.load().expect("load");
            disk.get(id).expect("task").clone()
        }
    }

    use crate::domain::{HumanStatus, TaskEdit};

    fn edit_elsewhere(edit: TaskEdit) -> impl FnOnce(&mut DomainState, uuid::Uuid) {
        move |domain, id| domain.edit_task(id, &edit).expect("edit")
    }

    /// The page saves only what the user changed. Everything another writer changed while it
    /// was open stays, whether or not the board had noticed yet.
    #[test]
    fn a_page_save_keeps_what_another_writer_changed_meanwhile() {
        for noticed in [false, true] {
            let mut h = Harness::page(&format!("disjoint-{noticed}"), "their notes", 80, 30);
            h.ctrl('e');
            h.type_text(" renamed");
            h.elsewhere(edit_elsewhere(TaskEdit {
                notes: Some(Some("their new notes".into())),
                thread: Some(Some("their-thread".into())),
                due: Some(Some("2026-11-30".into())),
                assignee: Some(Some(crate::domain::Assignee::person("sam"))),
                step_adds: vec!["their step".into()],
                ..TaskEdit::default()
            }));
            h.elsewhere(|domain, id| {
                domain.set_status(id, HumanStatus::Started).expect("start");
            });
            if noticed {
                h.step();
                h.step();
                h.find("their new notes");
                h.find("their step");
            }
            h.save_edit();
            let saved = h.stored();
            assert_eq!(saved.title, "the page renamed", "noticed: {noticed}");
            assert_eq!(saved.notes.as_deref(), Some("their new notes"));
            assert_eq!(saved.thread.as_deref(), Some("their-thread"));
            assert_eq!(saved.due.as_deref(), Some("2026-11-30"));
            assert_eq!(saved.assignee.as_deref(), Some("sam"));
            assert_eq!(saved.steps.len(), 1);
            assert_eq!(saved.status, HumanStatus::Started);
            assert_eq!(h.session.model.input_mode(), BoardInputMode::TaskPage);
            assert!(!h.session.model.task_session_dirty());
            h.find("their new notes");
        }
    }

    /// A page nobody is editing shows the task as it is now, and a later edit of one field
    /// starts from there.
    #[test]
    fn an_open_page_follows_the_task_it_shows() {
        let mut h = Harness::page("follows", "old notes", 80, 30);
        h.elsewhere(edit_elsewhere(TaskEdit {
            title: Some("their title".into()),
            notes: Some(Some("their notes".into())),
            ..TaskEdit::default()
        }));
        h.step();
        h.step();
        h.find("their title");
        h.find("their notes");
        h.ctrl('e');
        h.type_text("!");
        h.save_edit();
        assert_eq!(h.stored().title, "their title!");
        assert_eq!(h.stored().notes.as_deref(), Some("their notes"));
    }

    /// Both sides changed one field: the save is refused, the editor and its text stay, and
    /// nothing is lost on disk. Esc shows the other writer's version.
    #[test]
    fn a_field_changed_on_both_sides_is_refused_with_the_draft_kept() {
        for noticed in [false, true] {
            let mut h = Harness::page(&format!("same-field-{noticed}"), "old", 80, 30);
            h.ctrl('e');
            h.press(KeyCode::Tab);
            h.type_text(" mine");
            h.elsewhere(edit_elsewhere(TaskEdit {
                notes: Some(Some("theirs".into())),
                due: Some(Some("2026-11-30".into())),
                ..TaskEdit::default()
            }));
            if noticed {
                h.step();
                h.step();
            }
            h.save_edit();
            h.find("notes changed elsewhere");
            h.find("old mine");
            assert_eq!(h.session.model.input_mode(), BoardInputMode::EditNotes);
            assert_eq!(h.stored().notes.as_deref(), Some("theirs"));
            h.press(KeyCode::Esc);
            h.find("theirs");
            assert!(!h.session.model.task_session_dirty());
            assert!(!h.screen().contains("changed elsewhere"), "{}", h.screen());
        }
    }

    /// Saving again after the refusal puts the user's version over the one they were told about,
    /// and only that field. A change they have not been told about refuses again.
    #[test]
    fn saving_again_after_a_refusal_keeps_the_users_version() {
        let theirs = |notes: &str| {
            edit_elsewhere(TaskEdit {
                notes: Some(Some(notes.into())),
                due: Some(Some("2026-11-30".into())),
                ..TaskEdit::default()
            })
        };
        let mut h = Harness::page("save-again", "old", 80, 30);
        h.ctrl('e');
        h.press(KeyCode::Tab);
        h.type_text(" mine");
        h.elsewhere(theirs("theirs"));
        h.save_edit();
        h.find("notes changed elsewhere · shift+Enter again saves yours · esc keeps theirs");
        h.elsewhere(theirs("theirs, later"));
        h.save_edit();
        h.find("notes changed elsewhere");
        assert_eq!(h.stored().notes.as_deref(), Some("theirs, later"));

        h.save_edit();
        let saved = h.stored();
        assert_eq!(saved.notes.as_deref(), Some("old mine"));
        assert_eq!(
            saved.due.as_deref(),
            Some("2026-11-30"),
            "their other field"
        );
        assert_eq!(h.session.model.input_mode(), BoardInputMode::TaskPage);
        assert!(!h.screen().contains("changed elsewhere"), "{}", h.screen());
    }

    /// The same change made on both sides is no conflict.
    #[test]
    fn a_field_changed_to_the_same_value_on_both_sides_saves() {
        let mut h = Harness::page("same-value", "old", 80, 30);
        h.ctrl('e');
        h.type_text("!");
        h.elsewhere(edit_elsewhere(TaskEdit {
            title: Some("the page!".into()),
            ..TaskEdit::default()
        }));
        h.save_edit();
        assert_eq!(h.stored().title, "the page!");
        assert_eq!(h.session.model.input_mode(), BoardInputMode::TaskPage);
    }

    /// A step added from the page saves at once. That save brings in the other writer's notes,
    /// and must not make them look like the ones the user started from.
    #[test]
    fn a_step_added_mid_edit_does_not_hide_a_conflict() {
        let mut h = Harness::page("mid-edit-step", "old", 80, 30);
        h.ctrl('e');
        h.press(KeyCode::Tab);
        h.type_text(" mine");
        h.elsewhere(edit_elsewhere(TaskEdit {
            notes: Some(Some("theirs".into())),
            ..TaskEdit::default()
        }));
        // Tab leaves the notes for the `+ step` row.
        h.press(KeyCode::Tab);
        h.press(KeyCode::Enter);
        h.type_text("a step");
        h.press(KeyCode::Enter);
        assert_eq!(h.stored().steps.len(), 1, "the step saved");
        // Saving the whole edit from the next step's row, its text typed.
        h.type_text("another");
        h.save_edit();
        h.find("notes changed elsewhere");
        h.find("another");
        assert_eq!(h.stored().steps.len(), 1);
        assert_eq!(h.stored().notes.as_deref(), Some("theirs"));
    }

    /// Steps are judged one by one: renames of different steps both land, the same step renamed
    /// twice is refused, and a rename of a step that is gone says so once.
    #[test]
    fn step_renames_merge_step_by_step() {
        let with_steps = |label: &str| {
            let h = Harness::page(label, "notes", 80, 30);
            h.elsewhere(edit_elsewhere(TaskEdit {
                step_adds: vec!["one".into(), "two".into()],
                ..TaskEdit::default()
            }));
            let mut h = h;
            h.step();
            h.step();
            // The first step, renamed on its row.
            h.press(KeyCode::Down);
            h.ctrl('e');
            assert_eq!(h.session.model.input_mode(), BoardInputMode::EditStep);
            h.type_text(" mine");
            let steps = h
                .stored()
                .steps
                .iter()
                .map(|step| step.id)
                .collect::<Vec<_>>();
            (h, steps)
        };
        let texts = |h: &Harness| {
            let steps = h.stored().steps;
            steps.into_iter().map(|step| step.text).collect::<Vec<_>>()
        };

        let (mut h, steps) = with_steps("steps-apart");
        h.elsewhere(edit_elsewhere(TaskEdit {
            step_renames: vec![(steps[1], "two theirs".into())],
            ..TaskEdit::default()
        }));
        h.save_edit();
        assert_eq!(texts(&h), ["one mine", "two theirs"]);

        let (mut h, steps) = with_steps("steps-same");
        h.elsewhere(edit_elsewhere(TaskEdit {
            step_renames: vec![(steps[0], "one theirs".into())],
            ..TaskEdit::default()
        }));
        h.save_edit();
        h.find("a step changed elsewhere");
        h.find("one mine");
        assert_eq!(texts(&h), ["one theirs", "two"]);
        // Esc keeps theirs, also through the next save.
        h.press(KeyCode::Esc);
        h.find("one theirs");
        h.save_edit();
        assert_eq!(texts(&h), ["one theirs", "two"]);

        // Renamed there while the editor here was open, then let go: a new rename starts from
        // their text and is no conflict.
        let (mut h, steps) = with_steps("steps-again");
        h.elsewhere(edit_elsewhere(TaskEdit {
            step_renames: vec![(steps[0], "one theirs".into())],
            ..TaskEdit::default()
        }));
        h.step();
        h.step();
        h.press(KeyCode::Esc);
        h.ctrl('e');
        h.type_text(" too");
        h.save_edit();
        assert_eq!(texts(&h), ["one theirs too", "two"]);

        // Removed here, renamed there: refused once, and a second save removes it.
        for noticed in [false, true] {
            let (mut h, steps) = with_steps("steps-removed-here");
            h.ctrl('x');
            h.elsewhere(edit_elsewhere(TaskEdit {
                step_renames: vec![(steps[0], "one theirs".into())],
                ..TaskEdit::default()
            }));
            if noticed {
                h.step();
                h.step();
            }
            h.save_edit();
            h.find("a step changed elsewhere");
            assert_eq!(texts(&h), ["one theirs", "two"], "noticed: {noticed}");
            h.save_edit();
            assert_eq!(texts(&h), ["two"], "noticed: {noticed}");
        }

        // A field both sides changed, and a renamed step that is gone: one line says both.
        let (mut h, steps) = with_steps("steps-gone-and-field");
        h.press(KeyCode::BackTab);
        assert_eq!(h.session.model.input_mode(), BoardInputMode::EditNotes);
        h.type_text(" mine");
        h.elsewhere(edit_elsewhere(TaskEdit {
            notes: Some(Some("theirs".into())),
            step_removals: vec![steps[0]],
            ..TaskEdit::default()
        }));
        h.save_edit();
        h.find("notes changed, a renamed step removed elsewhere · shift+Enter saves yours");
        assert_eq!(h.stored().notes.as_deref(), Some("theirs"));
        h.save_edit();
        assert_eq!(h.stored().notes.as_deref(), Some("notes mine"));
        assert_eq!(texts(&h), ["two"]);

        let (mut h, steps) = with_steps("steps-gone");
        h.elsewhere(edit_elsewhere(TaskEdit {
            step_removals: vec![steps[0]],
            ..TaskEdit::default()
        }));
        h.save_edit();
        h.find("a step you renamed was removed elsewhere");
        assert_eq!(texts(&h), ["two"]);
        h.save_edit();
        assert!(!h.screen().contains("removed elsewhere"), "{}", h.screen());
        assert_eq!(texts(&h), ["two"]);
        assert_eq!(h.session.model.input_mode(), BoardInputMode::TaskPage);
    }

    /// The After picker lists the tasks it opened with. What is pinned there is added to the
    /// list as it is when the choice is made, so a task added elsewhere meanwhile stays, and one
    /// removed elsewhere stays gone.
    #[test]
    fn picked_prerequisites_join_the_ones_another_writer_changed() {
        const TASKS: [&str; 5] = ["the page", "kept", "dropped", "theirs", "mine"];
        let board = |label: &str| {
            let mut h = Harness::new(label, &TASKS);
            let id = h.session.domain.tasks()[0].id;
            h.session.domain.set_after(id, &[2, 3]).expect("after");
            h.session.store.save(&h.session.domain).expect("save");
            h.session.model.sync_from_domain(&h.session.domain);
            h.resize(80, 30);
            while h.session.model.selected_id() != Some(id) {
                h.press(KeyCode::Down);
            }
            h
        };
        let pin_mine_beside_theirs = |h: &mut Harness| {
            h.find("T1 runs after");
            h.type_text("mine");
            h.press(KeyCode::Enter);
            h.elsewhere(|domain, id| domain.set_after(id, &[2, 4]).map(|_| ()).expect("after"));
            h.step();
            h.step();
            h.save_edit();
        };

        // On the page, as part of its edit.
        let mut h = board("after-page");
        h.press(KeyCode::Enter);
        h.ctrl('e');
        let mut stops = 0;
        while h.session.model.input_mode() != BoardInputMode::SelectAfter {
            h.press(KeyCode::Tab);
            stops += 1;
            assert!(stops < 12, "no After field:\n{}", h.screen());
        }
        h.press(KeyCode::Enter);
        pin_mine_beside_theirs(&mut h);
        assert_eq!(h.stored().after, [2, 4], "nothing saved yet");
        h.save_edit();
        assert_eq!(h.stored().after, [2, 4, 5]);

        // From the board, saved by the picker itself.
        let mut h = board("after-board");
        h.press(KeyCode::Char(':'));
        h.type_text("set after");
        h.press(KeyCode::Enter);
        pin_mine_beside_theirs(&mut h);
        assert_eq!(h.stored().after, [2, 4, 5]);

        // Unpinned here, still listed there: it goes, and what they added stays.
        let mut h = board("after-unpinned");
        h.press(KeyCode::Char(':'));
        h.type_text("set after");
        h.press(KeyCode::Enter);
        h.find("\u{2713} T2 kept");
        h.press(KeyCode::Enter);
        assert!(!h.screen().contains("\u{2713} T2 kept"), "{}", h.screen());
        h.elsewhere(|domain, id| domain.set_after(id, &[2, 3, 4]).map(|_| ()).expect("after"));
        h.step();
        h.step();
        h.save_edit();
        assert_eq!(h.stored().after, [3, 4]);
    }

    /// Opening the edit and saving it untouched changes nothing and records nothing, also for
    /// values the page would write differently: spaces around notes, a thread from before names
    /// were normalised, a profile that is gone.
    #[test]
    fn an_untouched_page_save_records_nothing() {
        let mut h = Harness::page("untouched", "  spaced  \n\n", 80, 30);
        h.elsewhere(edit_elsewhere(TaskEdit {
            thread: Some(Some("Old Thread Name".into())),
            assignee: Some(Some(crate::domain::Assignee::agent("removed-profile"))),
            ..TaskEdit::default()
        }));
        h.step();
        h.step();
        let before = h.stored();
        h.ctrl('e');
        h.save_edit();
        assert_eq!(h.stored(), before);
        assert_eq!(h.session.model.input_mode(), BoardInputMode::TaskPage);
    }

    /// Whatever is half typed stays as typed when another writer changes the task: only drafts
    /// that still read as they did when the page showed them follow it.
    #[test]
    fn a_half_typed_field_is_never_replaced() {
        let mut h = Harness::page("half-typed", "old", 80, 30);
        h.ctrl('e');
        h.type_text(" ");
        h.elsewhere(edit_elsewhere(TaskEdit {
            title: Some("their title".into()),
            notes: Some(Some("their notes".into())),
            ..TaskEdit::default()
        }));
        h.step();
        h.step();
        assert_eq!(h.session.model.edit_buffer(), "the page ");
        h.find("their notes");
        h.type_text("two");
        h.save_edit();
        h.find("title changed elsewhere");
        assert_eq!(h.session.model.edit_buffer(), "the page two");
    }

    /// Its name, what breaks the store file, and how the status row's line about it starts.
    type StoreFault = (&'static str, fn(&std::path::Path), &'static str);

    /// What can happen to the store file under an open board, and the line that says so.
    fn store_faults() -> Vec<StoreFault> {
        fn rewrite(file: &std::path::Path, change: impl Fn(&str) -> String) {
            let text = std::fs::read_to_string(file).expect("read");
            std::fs::write(file, change(&text)).expect("write");
        }
        #[allow(unused_mut)]
        let mut faults: Vec<StoreFault> = vec![
            (
                "torn",
                |file| rewrite(file, |text| text[..text.len() / 2].to_string()),
                "can't read the task store: broken JSON at line",
            ),
            (
                "newer",
                |file| {
                    rewrite(file, |text| {
                        let version = crate::domain::STORE_FORMAT_VERSION;
                        let old = format!("\"format_version\": {version}");
                        assert!(text.contains(&old), "{text}");
                        text.replacen(&old, "\"format_version\": 9999", 1)
                    })
                },
                "the task store was written by a newer tsk · quit and reopen the board",
            ),
        ];
        // Taking the read permission away changes neither the file's size nor its time.
        #[cfg(unix)]
        faults.push((
            "unreadable",
            |file| {
                use std::os::unix::fs::PermissionsExt;
                std::fs::set_permissions(file, std::fs::Permissions::from_mode(0o000))
                    .expect("chmod");
            },
            "can't read the task store: Permission denied",
        ));
        faults
    }

    /// Put the store file back as it was.
    fn mend(file: &std::path::Path, bytes: &[u8]) {
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            std::fs::set_permissions(file, std::fs::Permissions::from_mode(0o600)).expect("chmod");
            if std::fs::read(file).expect("read") == bytes {
                return;
            }
        }
        std::fs::write(file, bytes).expect("mend");
    }

    /// A key that saves while the store cannot be read refuses on the status row: the board and
    /// the open draft stay. Once the store reads again the line goes, and the same key saves.
    #[test]
    fn a_store_that_cannot_be_read_never_closes_the_board_or_drops_a_draft() {
        for (fault, break_store, line) in store_faults() {
            // The quick-add line.
            let mut h = Harness::new(&format!("draft-{fault}"), &["first"]);
            let file = h.dir.join("tsk.json");
            h.press(KeyCode::Char('+'));
            h.type_text("kept draft");
            let bytes = std::fs::read(&file).expect("store");
            break_store(&file);
            h.press(KeyCode::Enter);
            assert!(h.screen().contains(line), "{fault}:\n{}", h.screen());
            h.find("kept draft");
            assert_eq!(h.session.model.input_mode(), BoardInputMode::QuickAdd);
            assert_eq!(
                h.session.domain.tasks().len(),
                1,
                "{fault}: nothing changed"
            );
            mend(&file, &bytes);
            h.press(KeyCode::Enter);
            assert!(!h.screen().contains(line), "{fault}:\n{}", h.screen());
            let saved = h.session.store.load().expect("load");
            assert!(
                saved.tasks().iter().any(|task| task.title == "kept draft"),
                "{fault}"
            );

            // A notes edit on the page, then a status key.
            let mut h = Harness::page(&format!("edit-{fault}"), "old", 80, 24);
            let file = h.dir.join("tsk.json");
            h.ctrl('e');
            h.press(KeyCode::Tab);
            h.type_text("new ");
            let bytes = std::fs::read(&file).expect("store");
            break_store(&file);
            h.save_edit();
            assert!(h.screen().contains(line), "{fault}:\n{}", h.screen());
            assert_eq!(h.session.model.input_mode(), BoardInputMode::EditNotes);
            let notes = |h: &Harness| h.session.domain.tasks()[0].notes.clone();
            assert_eq!(notes(&h).as_deref(), Some("old"), "{fault}");
            mend(&file, &bytes);
            h.save_edit();
            assert!(!h.screen().contains(line), "{fault}:\n{}", h.screen());
            let saved = h.session.store.load().expect("load");
            assert!(
                saved.tasks()[0]
                    .notes
                    .as_deref()
                    .is_some_and(|notes| { notes.contains("new ") && notes.contains("old") }),
                "{fault}: {:?}",
                saved.tasks()[0].notes
            );
            break_store(&file);
            h.ctrl('s');
            assert!(h.screen().contains(line), "{fault}:\n{}", h.screen());
            assert_eq!(
                h.session.domain.tasks()[0].status,
                saved.tasks()[0].status,
                "{fault}"
            );
            mend(&file, &std::fs::read(&file).unwrap_or(bytes));
        }
    }

    /// A key pressed in the project preview finds the store unreadable: both sides say so, and
    /// both stop once the store reads again, also when the file itself did not change.
    #[test]
    fn a_store_warning_from_the_project_preview_goes_once_the_store_reads() {
        for (fault, break_store, line) in store_faults() {
            for leave in [false, true] {
                let mut h = Harness::new(&format!("preview-{fault}"), &TITLES);
                let file = h.dir.join("tsk.json");
                h.resize(140, 40);
                h.press(KeyCode::Char('3'));
                h.press(KeyCode::Right);
                h.press(KeyCode::Right);
                assert!(h.session.model.project_right_seat_focused());
                let bytes = std::fs::read(&file).expect("store");
                break_store(&file);
                h.ctrl('s');
                assert!(h.screen().contains(line), "{fault}:\n{}", h.screen());
                if leave {
                    h.press(KeyCode::Left);
                    assert!(!h.session.model.project_right_seat_focused());
                    assert!(h.screen().contains(line), "{fault}:\n{}", h.screen());
                }
                mend(&file, &bytes);
                let now = std::time::Instant::now() + Duration::from_secs(6);
                let session = &mut h.session;
                crate::app::runtime::revalidate_board_at(
                    &session.store,
                    &mut session.domain,
                    &mut session.model,
                    &mut session.store_watch,
                    &session.save_recovery,
                    now,
                );
                h.step();
                assert!(!h.screen().contains(line), "{fault}:\n{}", h.screen());
                h.press(if leave { KeyCode::Right } else { KeyCode::Left });
                assert!(!h.screen().contains(line), "{fault}:\n{}", h.screen());
            }
        }
    }

    /// An idle board says the store stopped reading, though no key was pressed, and stops
    /// saying it once the store reads again.
    #[test]
    fn an_idle_board_says_when_the_store_stops_and_starts_reading() {
        for (fault, break_store, line) in store_faults() {
            // An unchanged file gives an idle board no reason to read it.
            if fault == "unreadable" {
                continue;
            }
            let mut h = Harness::new(&format!("idle-{fault}"), &["first"]);
            let file = h.dir.join("tsk.json");
            let bytes = std::fs::read(&file).expect("store");
            h.step();
            break_store(&file);
            h.step();
            h.step();
            assert!(!h.screen().contains(line), "one failure may be a writer's");
            h.step();
            assert!(h.screen().contains(line), "{fault}:\n{}", h.screen());
            let redraws = h.session.redraws;
            for _ in 0..20 {
                h.step();
            }
            assert_eq!(
                h.session.redraws, redraws,
                "{fault}: waiting paints nothing"
            );
            // Another key's message comes and goes over it.
            h.press(KeyCode::Char('/'));
            h.press(KeyCode::Esc);
            assert!(h.screen().contains(line), "{fault}:\n{}", h.screen());
            // Mended as another document, so the next tick reads it.
            let mut mended = bytes.clone();
            mended.push(b'\n');
            std::fs::write(&file, mended).expect("mend");
            h.step();
            h.step();
            assert!(!h.screen().contains(line), "{fault}:\n{}", h.screen());
        }
    }

    #[test]
    fn work_in_flight_paints_only_when_the_hub_says_it_landed() {
        let mut h = Harness::new("hub", &TITLES);
        h.step();
        let redraws = h.session.redraws;
        // A marked-set dispatch whose one launch has not landed: work in flight.
        h.session
            .model
            .begin_bulk_dispatch(crate::ui::board::BulkDispatchRun::new(
                crate::dispatch::LaunchBatch::new(1),
                1,
            ));
        for _ in 0..50 {
            assert_eq!(h.step(), Step::Continue);
        }
        assert_eq!(
            h.session.redraws, redraws,
            "nothing landed, so nothing paints"
        );

        let waker = h.session.env.waker.clone();
        std::thread::spawn(move || waker.wake(WorkerEvent::Launch))
            .join()
            .expect("worker");
        h.step();
        assert_eq!(h.session.redraws, redraws + 1, "a landing paints once");
        for _ in 0..10 {
            h.step();
        }
        assert_eq!(h.session.redraws, redraws + 1);
    }

    /// Whatever was asked of a machine in vain, the open board says that it is away, until
    /// something reaches it. No hub runs here.
    #[test]
    fn a_machine_that_did_not_answer_reads_offline_on_the_open_board() {
        use crate::dispatch::exec::{Connector, LinkError, Linked, OwnerApprovals};
        use crate::domain::EnvId;
        struct Away;
        impl Connector for Away {
            fn connect(&self, _: &EnvId) -> Result<Linked, LinkError> {
                Err(LinkError::Unreachable("vps: no route to host".into()))
            }
        }
        let mut h = Harness::new("away", &TITLES);
        let vps = EnvId::parse("vps-1").expect("id");
        h.session
            .domain
            .register_environment(&vps, "vps")
            .expect("env");
        h.session.model.sync_from_domain(&h.session.domain);
        h.session.env.router =
            ExecutionRouter::through(Away, OwnerApprovals::new("/nonexistent", true));
        h.step();
        assert!(!h.screen().contains("offline"));
        let there = h.session.env.router.remote(&vps);
        assert!(there.branches(std::path::Path::new("/srv/app")).is_err());
        h.step();
        assert!(h.session.model.env_offline(&vps));
        h.step();
        assert!(h.screen().contains("vps offline"), "{}", h.screen());
    }

    #[test]
    fn a_default_branch_found_while_idle_paints_without_a_key() {
        crate::git_base::stretch_default_deadlines_for_tests();
        static SEQ: AtomicUsize = AtomicUsize::new(0);
        let repo = std::env::temp_dir().join(format!(
            "tsk-session-branch-repo-{}-{}",
            std::process::id(),
            SEQ.fetch_add(1, Ordering::Relaxed)
        ));
        std::fs::create_dir_all(&repo).expect("repo dir");
        let git = |args: &[&str]| {
            let status = std::process::Command::new("git")
                .arg("-C")
                .arg(&repo)
                .args(args)
                .stdout(std::process::Stdio::null())
                .stderr(std::process::Stdio::null())
                .status()
                .expect("git runs");
            assert!(status.success(), "git {args:?}");
        };
        git(&["init", "-q"]);
        git(&[
            "symbolic-ref",
            "refs/remotes/origin/HEAD",
            "refs/remotes/origin/trunk",
        ]);
        let repo_path = repo.to_string_lossy().into_owned();
        let mut h = Harness::in_repo("branch", &["branch task"], &repo_path);
        h.step();
        h.send(Event::Key(KeyEvent::new(
            KeyCode::Enter,
            KeyModifiers::NONE,
        )));
        h.find("⎇ default");

        // The lookup lands while nothing else happens: no key, no store write.
        let deadline = Instant::now() + Duration::from_secs(10);
        while h.session.model.default_branch_lookup_running() {
            assert!(Instant::now() < deadline, "the lookup lands");
            std::thread::sleep(Duration::from_millis(5));
        }
        h.step();
        h.find("⎇ trunk (default)");
        let _ = std::fs::remove_dir_all(&repo);
    }

    #[test]
    fn a_click_reads_the_painted_hit_map_instead_of_painting_again() {
        let mut h = Harness::new("click", &TITLES);
        h.step();
        let target = h.find("copy delta");
        let id = h
            .session
            .domain
            .tasks()
            .iter()
            .find(|task| task.title == "copy delta")
            .expect("task")
            .id;
        assert_ne!(h.session.model.selected_id(), Some(id));

        let scratch = crate::ui::board::scratch_hit_maps();
        h.mouse(MouseEventKind::Down(MouseButton::Left), target.x, target.y);
        h.mouse(MouseEventKind::Up(MouseButton::Left), target.x, target.y);

        assert_eq!(h.session.model.selected_id(), Some(id), "the click landed");
        assert_eq!(
            crate::ui::board::scratch_hit_maps(),
            scratch,
            "no scratch paint for the click"
        );
        assert!(h.copied.borrow().is_empty(), "a click copies nothing");
    }
}
