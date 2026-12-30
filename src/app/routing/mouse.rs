use crate::ui::board::{resolve_board_command, BoardInputMode, BoardModel};
use crate::ui::input::{BoardIntent, HomePress};
use crate::ui::mouse::{
    map_responsive_board_mouse, map_scrollbar_mouse, scrollbar_hit_at, wide_mouse_focus_intent,
    ScrollbarMouse,
};
use crossterm::event::Event;
use ratatui_core::layout::{Position, Rect};

use crate::app::routing::{
    board_intent_for_presentation, board_intent_target_mut, resolve_board_surface,
    BoardIntentTarget,
};

/// Whether a press outside the focused column still reaches dispatch: an explicit row
/// select, a stage slide (`←` from the rail, `→` into the task column), a modal close
/// route, or a focus transfer.
///
/// This is the Down-time half of the press gate; the Up-time half re-maps the same press in
/// `board_mouse_intent`. Both call `map_responsive_board_mouse` over the same model and hit
/// map with no intent in between, so they must agree: keep this predicate in lockstep with
/// the mapper's wide routing (see the invariant at the `Down(MouseButton::Left)` arm).
pub(in crate::app) fn press_survives_off_focus(
    responsive_intent: Option<&BoardIntent>,
    mode: BoardInputMode,
    task_focus_candidate: Option<&BoardIntent>,
) -> bool {
    let slide_or_select = matches!(
        responsive_intent,
        Some(
            BoardIntent::FocusBoardAndSelectIndex(_)
                | BoardIntent::SelectProjectRow(_)
                | BoardIntent::PressHomeRow(..)
                | BoardIntent::PressHomeProject(..)
                | BoardIntent::StageLeft
                | BoardIntent::StageRight
        )
    );
    let existing_mode_route = matches!(
        (mode, responsive_intent),
        (BoardInputMode::Help, Some(BoardIntent::CloseHelp))
            | (
                BoardInputMode::Palette,
                Some(BoardIntent::CloseCommandSurface)
            )
    );
    slide_or_select || existing_mode_route || task_focus_candidate.is_some()
}

/// Keep a row gesture attached to its original cell and task across a column reflow.
/// The reducer's existing clock authorizes continuation only after successful selection.
/// A Projects-preview group sub-header rides the same gesture: its first click slides the
/// preview from Split to Rail, which moves the header out from under the pointer.
#[derive(Default)]
pub(in crate::app) struct ReflowRowClick(pub(in crate::app) Option<(Position, Rect, uuid::Uuid)>);

impl ReflowRowClick {
    pub(in crate::app) fn clear(&mut self) {
        self.0 = None;
    }

    pub(in crate::app) fn observe(&mut self, event: &Event) {
        use crossterm::event::{MouseButton, MouseEventKind};
        match event {
            Event::Mouse(mouse) if mouse.kind == MouseEventKind::Down(MouseButton::Left) => {
                if self
                    .0
                    .is_some_and(|(pos, _, _)| pos != Position::new(mouse.column, mouse.row))
                {
                    self.clear();
                }
            }
            Event::Mouse(mouse)
                if matches!(
                    mouse.kind,
                    MouseEventKind::Up(MouseButton::Left) | MouseEventKind::Moved
                ) => {}
            _ => self.clear(), // keys, resize, wheel, drag, other buttons and focus changes
        }
    }

    pub(in crate::app) fn target(
        &self,
        model: &BoardModel,
        area: Rect,
        mouse: crossterm::event::MouseEvent,
    ) -> Option<uuid::Uuid> {
        use crossterm::event::{MouseButton, MouseEventKind};
        let (pos, frame, id) = self.0?;
        let same_press = mouse.kind == MouseEventKind::Down(MouseButton::Left)
            && pos == Position::new(mouse.column, mouse.row)
            && frame == area
            && model.input_mode() == BoardInputMode::Normal;
        let continues = if crate::ui::queue::is_fold_header_id(id) {
            model.wide_stage() == crate::ui::tier::WideStage::Rail
                && model.project_right_seat_focused()
                && model
                    .right_seat()
                    .is_some_and(|right| right.pending_group_header_double_click(id))
        } else {
            model.wide_stage() == crate::ui::tier::WideStage::Split
                && model.pending_row_double_click(id)
        };
        (same_press && continues).then_some(id)
    }
}

/// Run the release-time task focus handoff before mapping the same click.
///
/// The dispatcher is the real save-recovery-aware event-loop boundary in production and a
/// direct reducer in tests. Keeping both operations in this helper pins their ordering.
pub(in crate::app) fn board_mouse_click_intent_after_focus<E>(
    area: Rect,
    model: &mut BoardModel,
    painted_hits: &crate::ui::render::QueueHitMap,
    live_hits: Option<&crate::ui::render::QueueHitMap>,
    reflow_click: &mut ReflowRowClick,
    click: crossterm::event::MouseEvent,
    mut dispatch_focus: impl FnMut(&mut BoardModel, BoardIntent) -> Result<bool, E>,
) -> Result<(bool, Option<BoardIntent>), E> {
    // Consume the second release before preview controls or reflowed rows can see it.
    if let Some(id) = reflow_click.target(model, area, click) {
        reflow_click.clear();
        if crate::ui::queue::is_fold_header_id(id) {
            return Ok((false, Some(BoardIntent::ClickHeader(id))));
        }
        // On the list of all Homes the place is said for its Home, and the row is that of the cursor.
        let intent = (model.selected_id() == Some(id))
            .then(|| {
                model
                    .visible_ids()
                    .iter()
                    .position(|&visible| visible == id)
                    .map(BoardIntent::FocusBoardAndSelectIndex)
            })
            .flatten();
        return Ok((false, intent));
    }
    reflow_click.clear();
    if let Some(focus) = wide_mouse_focus_intent(model, painted_hits, area, click) {
        if dispatch_focus(model, focus)? {
            return Ok((true, None));
        }
        // The stage moved under the pointer, so the columns may have changed width. The
        // click still names the control the user saw: dispatch it against the painted frame
        // rather than a repaint whose rows no longer line up with the press.
        resolve_board_surface(area, model);
        let mapped = map_responsive_board_mouse(model, painted_hits, area, click);
        disarm_double_clicks(model, area, click, painted_hits, mapped.as_ref());
        let intent = mapped
            .and_then(|intent| board_intent_for_presentation(area, model, intent))
            .and_then(|intent| {
                resolve_board_command(
                    mouse_intent_target_mut(model, area, click, painted_hits, &intent),
                    intent,
                )
            });
        if let Some(BoardIntent::ClickHeader(id)) = intent {
            reflow_click.0 = Some((Position::new(click.column, click.row), area, id));
        }
        return Ok((false, intent));
    }
    let intent = board_mouse_intent_reusing(area, model, click, live_hits);
    if matches!(
        model.wide_stage(),
        crate::ui::tier::WideStage::FullBoard | crate::ui::tier::WideStage::Rail
    ) && matches!(
        model.input_mode(),
        BoardInputMode::Normal | BoardInputMode::TaskPage
    ) {
        if let Some(BoardIntent::FocusBoardAndSelectIndex(index)) = intent.as_ref() {
            if let Some(&id) = model.visible_ids().get(*index) {
                reflow_click.0 = Some((Position::new(click.column, click.row), area, id));
            }
        }
        if let Some(BoardIntent::PressHomeRow(row, HomePress::Focus)) = intent.as_ref() {
            reflow_click.0 = Some((Position::new(click.column, click.row), area, row.id));
        }
    }
    Ok((false, intent))
}

/// Route a scrollbar event, focusing and repainting a task preview before page dispatch.
///
/// Board-focused previews paint from a clone, so their scrollbar can advertise a different
/// wrapping bound from the retained page session. Once focus transfers, one scratch paint
/// refreshes that retained bound before the clicked offset reaches the reducer.
pub(in crate::app) fn board_scrollbar_mouse_route<E>(
    area: Rect,
    model: &mut BoardModel,
    painted_hits: &crate::ui::render::QueueHitMap,
    reflow_click: &ReflowRowClick,
    mouse: crossterm::event::MouseEvent,
    dragging: &mut bool,
    mut dispatch_focus: impl FnMut(&mut BoardModel, BoardIntent) -> Result<bool, E>,
) -> Result<(bool, BoardInputMode, ScrollbarMouse), E> {
    use crossterm::event::{MouseButton, MouseEventKind};

    if reflow_click.target(model, area, mouse).is_some() {
        return Ok((false, model.input_mode(), ScrollbarMouse::Miss));
    }
    let task_scrollbar_press = matches!(mouse.kind, MouseEventKind::Down(MouseButton::Left))
        && matches!(
            scrollbar_hit_at(painted_hits, Position::new(mouse.column, mouse.row)),
            Some(BoardIntent::PageScrollTo(_))
        );
    let preview_focus = if task_scrollbar_press {
        wide_mouse_focus_intent(model, painted_hits, area, mouse)
    } else {
        None
    };
    let refresh_retained_bound = preview_focus.is_some();
    if let Some(focus) = preview_focus {
        if dispatch_focus(model, focus)? {
            return Ok((true, model.input_mode(), ScrollbarMouse::Consumed));
        }
    }
    let mode = resolve_board_surface(area, model);
    let routed = if refresh_retained_bound {
        let refreshed_hits = crate::ui::board::board_hit_map(area, model);
        map_scrollbar_mouse(mode, &refreshed_hits, mouse, dragging)
    } else {
        map_scrollbar_mouse(mode, painted_hits, mouse, dragging)
    };
    Ok((false, mode, routed))
}

/// Seat a mouse-mapped intent belongs on: the focused right column, or the outer board.
///
/// `resolve_board_surface` does not collapse anything on shrink; it only returns the model's
/// input mode. The hit-map comes from [`crate::ui::board::board_hit_map`], the same painter
/// [`draw_board`] uses, so the click and the screen the user is looking at can never disagree
/// about where a control is. The area gate and command resolution afterward are the same ones
/// the key and paste routes already pass through.
pub(in crate::app) fn mouse_intent_target(
    model: &BoardModel,
    area: Rect,
    mouse: crossterm::event::MouseEvent,
    painted_hits: &crate::ui::render::QueueHitMap,
    intent: &BoardIntent,
) -> BoardIntentTarget {
    let pos = Position::new(mouse.column, mouse.row);
    let responsive = model.responsive_geometry(area);
    let right_surface = model.project_right_seat_focused()
        && responsive.task.contains(pos)
        && !matches!(
            intent,
            BoardIntent::StageLeft
                | BoardIntent::StageRight
                | BoardIntent::SelectProjectRow(_)
                | BoardIntent::PressHomeProject(..)
        );
    // The list of names over the footer's quick-add line is the line's, whatever it covers.
    let in_footer = painted_hits
        .footer
        .is_some_and(|footer| footer.contains(pos))
        || matches!(intent, BoardIntent::QuickAddCompleteAt(_));
    let right_footer = model.project_right_seat_focused()
        && in_footer
        && !matches!(intent, BoardIntent::ListScrollTo(_));
    if right_surface || right_footer {
        BoardIntentTarget::Focused
    } else {
        BoardIntentTarget::Outer
    }
}

/// Disarm pending double-clicks on both seats for one left press, keeping only the arm the
/// press itself continues on the seat its intent lands on.
fn disarm_double_clicks(
    model: &mut BoardModel,
    area: Rect,
    mouse: crossterm::event::MouseEvent,
    painted_hits: &crate::ui::render::QueueHitMap,
    intent: Option<&BoardIntent>,
) {
    let on_right_seat = model.project_right_seat_focused()
        && intent.is_some_and(|intent| {
            mouse_intent_target(model, area, mouse, painted_hits, intent)
                == BoardIntentTarget::Focused
        });
    model.disarm_double_clicks(intent, on_right_seat);
}

pub(in crate::app) fn mouse_intent_target_mut<'a>(
    model: &'a mut BoardModel,
    area: Rect,
    mouse: crossterm::event::MouseEvent,
    painted_hits: &crate::ui::render::QueueHitMap,
    intent: &BoardIntent,
) -> &'a mut BoardModel {
    let target = mouse_intent_target(model, area, mouse, painted_hits, intent);
    board_intent_target_mut(model, target)
}

#[cfg(test)]
pub(in crate::app) fn board_mouse_intent(
    area: Rect,
    model: &mut BoardModel,
    mouse: crossterm::event::MouseEvent,
) -> Option<BoardIntent> {
    board_mouse_intent_reusing(area, model, mouse, None)
}

/// [`board_mouse_intent`], reading a left press against `live_hits` when the event loop's
/// painted hit map still describes this model and size, instead of a scratch paint.
pub(in crate::app) fn board_mouse_intent_reusing(
    area: Rect,
    model: &mut BoardModel,
    mouse: crossterm::event::MouseEvent,
    live_hits: Option<&crate::ui::render::QueueHitMap>,
) -> Option<BoardIntent> {
    // crossterm's `EnableMouseCapture` turns on all-motion tracking, so
    // a bare pointer move over the pane arrives as an `Event::Mouse` too -- at a rate that
    // can saturate the event loop. `map_board_mouse` only ever acts on
    // `Down(Left)`/`ScrollUp`/`ScrollDown` (every other kind falls through its own leading
    // match to `None`), so gate on the event kind *before* paying for a full board paint
    // (`board_hit_map` renders into a scratch `TestBackend`) and before
    // `resolve_board_surface` runs for a kind that was never going to dispatch anything.
    // `resolve_board_surface` only returns the model's input mode; it has no shrink-collapse
    // side effects. Gate first so motion never pays for the hit-map or that call.
    use crossterm::event::{MouseButton, MouseEventKind};
    if !matches!(
        mouse.kind,
        MouseEventKind::Down(MouseButton::Left)
            | MouseEventKind::ScrollUp
            | MouseEventKind::ScrollDown
    ) {
        return None;
    }
    resolve_board_surface(area, model);
    // Minor 3: `board_hit_map` renders a full scratch paint
    // (`TestBackend`) to recover the hit-map, but `map_board_mouse` only ever reads it for
    // `Down(Left)` -- its `ScrollUp`/`ScrollDown` arm resolves through `wheel_board_intent`
    // before the hit-map parameter is touched at all. Continuous scrolling arrives in
    // bursts, and the scratch paint cost (1.15ms at 50 tasks, 5.95ms at 200) was being paid
    // on every one of them for a value the wheel path never reads. Build it only for the
    // one event kind that actually consults it.
    let scratch;
    let hits = match live_hits {
        Some(live) if matches!(mouse.kind, MouseEventKind::Down(MouseButton::Left)) => {
            debug_assert_eq!(
                live,
                &crate::ui::board::scratch_hit_map(area, model),
                "the painted hit map no longer matches the model it is reused for"
            );
            live
        }
        _ => {
            scratch = if matches!(mouse.kind, MouseEventKind::Down(MouseButton::Left)) {
                crate::ui::board::board_hit_map(area, model)
            } else {
                crate::ui::render::QueueHitMap::default()
            };
            &scratch
        }
    };
    let intent = map_responsive_board_mouse(model, hits, area, mouse);
    if matches!(mouse.kind, MouseEventKind::Down(MouseButton::Left)) {
        // Any other left press disarms a pending index-row or header double-click: inert
        // cells and other controls (tabs, chips, search) alike. The target's own second
        // press keeps its arm, or the double-click could never land.
        disarm_double_clicks(model, area, mouse, hits, intent.as_ref());
    }
    let intent = intent?;
    let intent = board_intent_for_presentation(area, model, intent)?;
    resolve_board_command(
        mouse_intent_target_mut(model, area, mouse, hits, &intent),
        intent,
    )
}
