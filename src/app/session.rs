//! The board's event loop as a driver over any terminal backend and event source.
//!
//! `run_board_loop` steps one [`BoardSession`] over the real terminal; tests step the same
//! session over a `TestBackend` and scripted events, so what the loop paints, how often, and
//! what a drag copies are pinned on the production path rather than on a copy of it.
//!
//! A frame paints only when something changed: an input event (bare pointer motion aside), a
//! background result the model asked to show, work still in flight, or an age label due to
//! tick over. An idle board on a quiet store paints nothing.

use std::io::{self, Write};
use std::time::{Duration, Instant};

use crossterm::event::{Event, KeyCode, KeyModifiers};
use ratatui_core::backend::Backend;
use ratatui_core::layout::{Position, Rect};
use ratatui_core::terminal::Terminal;

use super::worker_hub::{WorkerHub, WorkerWaker};
use super::{board_background_step, mouse_intent_target};
use super::{
    board_idle_tick, board_key_intent, board_mouse_click_intent_after_focus, board_paste_intent,
    board_scrollbar_mouse_route, board_takes_key, clamp_position_to_area, copy_drag_selection,
    dispatch_board_intent_in, drag_content_area, handle_board_intent_in, redraw_on_request,
    sync_frame_presentation, take_pending_after_paint, tick_drag_autoscroll, BoardDispatchRoute,
    BoardIntentTarget, FramePoll, ReflowRowClick, RoutedBoardIntent, StoreWatch,
};
use crate::dispatch::{self, HostKind, SystemDispatchHost};
use crate::domain::DomainState;
use crate::open::Opener;
use crate::save_recovery::SaveRecovery;
use crate::store::TaskStore;
use crate::ui::board::{draw_board, BoardModel};
use crate::ui::input::BoardIntent;
use crate::ui::mouse::{
    focused_mouse_area, map_responsive_board_mouse, press_on_focused_surface,
    wide_mouse_focus_intent, ScrollbarMouse, TerminalInputGuard,
};
use crate::ui::render::QueueHitMap;
use crate::ui::scheduler;
use crate::ui::text_select::{copyable_line_at, frame_text_rows, selection_text};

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

/// What a board session reads from its environment once, at the start.
#[derive(Debug, Clone)]
pub(crate) struct SessionEnv {
    pub(crate) host_kind: HostKind,
    pub(crate) rex_here: dispatch::rex::RexHere,
    /// `TSK_NO_UPDATE_CHECK`: the session never polls the release check.
    pub(crate) update_opt_out: bool,
    /// Wakes the session's loop when work its hosts run off the event loop lands.
    pub(crate) waker: WorkerWaker,
    /// Opens an artifact in the system's own app.
    pub(crate) opener: Opener,
}

impl SessionEnv {
    pub(crate) fn detect() -> Self {
        Self {
            host_kind: HostKind::detect(),
            rex_here: HostKind::rex_here(),
            update_opt_out: crate::update::opt_out(),
            waker: WorkerWaker::none(),
            // A unit test that forgets to pass its own opener launches nothing.
            opener: if cfg!(test) {
                Opener::new(|_| Ok(()))
            } else {
                Opener::system()
            },
        }
    }

    /// The real dispatch host for a board: launchers live beside the board's own store.
    pub(crate) fn dispatch_host(&self, store: &TaskStore) -> SystemDispatchHost {
        SystemDispatchHost::in_state_dir(store.path())
            .on(self.host_kind)
            .in_rex(self.rex_here.clone())
            .waking(self.waker.clone())
    }
}

/// Whether the loop goes round again.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Step {
    Continue,
    Quit,
}

/// The last frame painted: its hit map, the size and render generation it was painted at,
/// and its text while a left-button gesture needs it.
#[derive(Debug, Default)]
struct PaintedFrame {
    hits: QueueHitMap,
    key: Option<(Rect, u64)>,
    /// Painted rows, captured only while a press, drag, or selection is live: a drag slices
    /// its copy from these, and nothing else reads them.
    rows: Vec<String>,
}

impl PaintedFrame {
    /// The painted hit map when it still describes the model at `area` and `render_gen`.
    fn live_hits(&self, area: Rect, render_gen: u64) -> Option<&QueueHitMap> {
        (self.key == Some((area, render_gen))).then_some(&self.hits)
    }
}

/// One board session: the store, its state, the view model, and the loop's own bookkeeping.
pub(crate) struct BoardSession {
    pub(crate) store: TaskStore,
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
    /// A left press whose row text becomes the drag's copy origin once the next frame paints.
    pending_copy_origin: Option<u16>,
    clipboard: Box<dyn FnMut(&str) -> bool>,
    /// Where background work says it landed.
    hub: WorkerHub,
    /// Frames painted, for tests and benches.
    pub(crate) redraws: u64,
}

impl BoardSession {
    pub(crate) fn new(
        store: TaskStore,
        domain: DomainState,
        mut model: BoardModel,
        quick_capture: bool,
        mut env: SessionEnv,
        area: Rect,
    ) -> Self {
        if env.update_opt_out {
            model.set_update_check(None);
        }
        let hub = WorkerHub::new();
        env.waker = hub.waker();
        model.attach_worker_waker(hub.waker());
        // `load_board` just read the store, so seed the watch from that snapshot: the first
        // idle tick must not immediately re-merge what is already loaded.
        let store_watch = StoreWatch::seeded(&store);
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
            pending_copy_origin: None,
            clipboard: Box::new(crate::ui::text_select::copy_to_clipboard),
            hub,
            redraws: 0,
        }
    }

    /// Send copied text somewhere other than the terminal's clipboard (tests).
    #[cfg(test)]
    pub(crate) fn with_clipboard(mut self, clipboard: impl FnMut(&str) -> bool + 'static) -> Self {
        self.clipboard = Box::new(clipboard);
        self
    }

    fn mark_dirty(&mut self) {
        self.dirty = true;
        self.render_gen = self.render_gen.wrapping_add(1);
    }

    /// A left-button gesture is live, so the painted text must be kept for it. A press sets
    /// `last_drag_row` and only a release or a cancel clears it, so a frame painted while the
    /// button is held (with or without Drag events) keeps its rows for the copy on release.
    fn wants_rows(&self) -> bool {
        self.pending_copy_origin.is_some()
            || self.drag_gesture.last_drag_row().is_some()
            || self.model.text_selection().is_some()
    }

    /// One turn of the loop: background work, a paint when due, then one event or an idle
    /// tick.
    pub(crate) fn step<B, W, E>(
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
        // before painting.
        let host_kind = self.env.host_kind;
        board_background_step(
            &self.store,
            &mut self.domain,
            &mut self.model,
            &mut self.save_recovery,
            host_kind,
            &mut self.env.dispatch_host(&self.store),
            &mut |naming| drop(dispatch::spawn_agent_naming(host_kind, naming)),
        )?;
        if self.model.quit_after_cleanup_due() {
            return Ok(Step::Quit);
        }
        // Settle, paint, then wait. The wait is only the Frame Scheduler's idle floor.
        let next = if self.pending_event.is_some() {
            let mut pending = self.pending_event.take();
            take_pending_after_paint(&mut pending, || self.paint(terminal))?.expect("pending event")
        } else {
            let watch_before = self.store_watch;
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
                self.settle_copy_origin();
            }
            if self.store_watch != watch_before {
                // A merge from disk landed after the paint.
                self.mark_dirty();
            }
            if poll == FramePoll::Idle {
                if let Some(auto) = self.drag_gesture.autoscroll() {
                    let content = drag_content_area(&self.model, self.area);
                    tick_drag_autoscroll(
                        &mut self.model,
                        &mut self.drag_gesture,
                        auto,
                        &self.frame.rows,
                        &self.frame.hits.copyable,
                        content,
                    );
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
        self.settle_copy_origin();
        Ok(())
    }

    /// A press waits for the next frame's text to name its copy origin: the row under it,
    /// as painted.
    fn settle_copy_origin(&mut self) {
        let Some(y) = self.pending_copy_origin.take() else {
            return;
        };
        if let Some(line) = copyable_line_at(&self.frame.rows, &self.frame.hits.copyable, y) {
            self.drag_gesture.ensure_copy_origin(line);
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
        let env = &self.env;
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
                self.pending_copy_origin = None;
                self.scrollbar_drag = false;
                let Some(RoutedBoardIntent {
                    intent,
                    target,
                    return_to_index,
                }) = board_key_intent(&mut self.model, area, key)
                else {
                    return Ok(Step::Continue);
                };
                if dispatch_board_intent_in(
                    env,
                    &self.store,
                    &mut self.domain,
                    &mut self.model,
                    BoardDispatchRoute { area, target },
                    intent,
                    &mut self.save_recovery,
                    quick_capture,
                )? {
                    return Ok(Step::Quit);
                }
                if return_to_index
                    && dispatch_board_intent_in(
                        env,
                        &self.store,
                        &mut self.domain,
                        &mut self.model,
                        BoardDispatchRoute {
                            area,
                            target: BoardIntentTarget::Outer,
                        },
                        BoardIntent::StageLeft,
                        &mut self.save_recovery,
                        quick_capture,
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
                if dispatch_board_intent_in(
                    env,
                    &self.store,
                    &mut self.domain,
                    &mut self.model,
                    BoardDispatchRoute { area, target },
                    intent,
                    &mut self.save_recovery,
                    quick_capture,
                )? {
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
            pending_copy_origin,
            clipboard,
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
                *pending_copy_origin = None;
                let target = mouse_intent_target(model, area, mouse, frame_hits, &intent);
                if dispatch_board_intent_in(
                    env,
                    store,
                    domain,
                    model,
                    BoardDispatchRoute { area, target },
                    intent,
                    save_recovery,
                    quick_capture,
                )? {
                    return Ok(Step::Quit);
                }
                return Ok(Step::Continue);
            }
            ScrollbarMouse::Consumed => {
                reflow_click.clear();
                drag_gesture.clear();
                *pending_copy_origin = None;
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
                    *pending_copy_origin = None;
                    return Ok(Step::Continue);
                }
                if let Some(sel) = model.text_selection() {
                    if let Some(text) = selection_text(&frame.rows, &frame.hits.copyable, &sel) {
                        if let Some(first) = text.lines().next() {
                            drag_gesture.ensure_copy_origin(first.to_string());
                        }
                    }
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
                *pending_copy_origin = None;
                match drag_gesture.handle(DragSelectPhase::Release, pos, model.text_selection()) {
                    DragSelectOutcome::Copy => {
                        copy_drag_selection(
                            model,
                            &frame.rows,
                            &frame.hits.copyable,
                            drag_gesture.captured_before(),
                            drag_gesture.captured_after(),
                            drag_gesture.copy_origin(),
                            clipboard,
                        );
                        return Ok(Step::Continue);
                    }
                    DragSelectOutcome::Click(down) => {
                        model.clear_text_selection();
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
                    *pending_copy_origin = None;
                    return Ok(Step::Continue);
                }
                if focused {
                    model.begin_mouse_press(pos);
                } else {
                    model.end_mouse_press();
                }
                let _ = drag_gesture.handle(DragSelectPhase::Press, pos, None);
                // The press row's text names the copy origin. The frame painted before this
                // press kept no text, so the origin is read from the next one: a press alone
                // changes no row's text.
                *pending_copy_origin = Some(pos.y);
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
        if dispatch_board_intent_in(
            env,
            store,
            domain,
            model,
            BoardDispatchRoute { area, target },
            intent,
            save_recovery,
            quick_capture,
        )? {
            return Ok(Step::Quit);
        }
        Ok(Step::Continue)
    }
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
            frame.rows = frame_text_rows(f.buffer_mut());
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
    use crate::ui::mouse::enable_terminal_input_on;
    use crate::ui::text_select::TextSelection;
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
            frame_text_rows(self.terminal.backend().0.buffer())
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
        let painted = h.rows();
        let copyable = crate::ui::board::board_hit_map(h.session.area, &h.session.model).copyable;

        h.mouse(MouseEventKind::Down(MouseButton::Left), from.x, from.y);
        h.mouse(MouseEventKind::Drag(MouseButton::Left), to.x, to.y);
        h.mouse(MouseEventKind::Up(MouseButton::Left), to.x, to.y);

        let expected = selection_text(&painted, &copyable, &TextSelection::new(from, to))
            .expect("the selection covers text");
        assert_eq!(*h.copied.borrow(), vec![expected.clone()]);
        assert!(
            expected.starts_with("copy bravo") && expected.ends_with("copy delta"),
            "{expected:?}"
        );
        assert!(expected.contains("copy charlie"), "{expected:?}");
    }

    #[test]
    fn a_press_held_through_a_repaint_still_copies_on_release() {
        let mut h = Harness::new("held", &TITLES);
        h.step();
        let from = h.find("copy bravo");
        let delta = h.find("copy delta");
        let to = Position::new(delta.x + "copy delta".len() as u16 - 1, delta.y);
        let painted = h.rows();
        let copyable = crate::ui::board::board_hit_map(h.session.area, &h.session.model).copyable;

        // A host that sends no Drag: Down, a frame painted while the button is held, then Up.
        h.mouse(MouseEventKind::Down(MouseButton::Left), from.x, from.y);
        let redraws = h.session.redraws;
        h.session.model.request_repaint();
        h.step();
        assert_eq!(h.session.redraws, redraws + 1, "the held press repaints");
        h.mouse(MouseEventKind::Up(MouseButton::Left), to.x, to.y);

        let expected = selection_text(&painted, &copyable, &TextSelection::new(from, to))
            .expect("the selection covers text");
        assert_eq!(*h.copied.borrow(), vec![expected]);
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
