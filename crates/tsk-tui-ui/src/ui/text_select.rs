//! Mouse text selection over the painted frame, and its clipboard bridge.
//!
//! The board captures the mouse (clicks peek rows, drags were dead weight), so
//! native terminal selection is unavailable while tsk runs. This module gives that
//! dead weight a job: a left-button drag marks a screen region, the frame's painted
//! cells inside that region are the copied text ("copy what you see"), and release
//! hands the text to the system clipboard through the OSC 52 escape sequence. No
//! clipboard crate: the terminal (or the host multiplexer) performs the copy,
//! exactly as it would for a native selection.
//!
//! What counts as copyable is declared by the painters, not inferred: every
//! surface pushes its content rects into `QueueHitMap::copyable` beside the paint
//! (task rows, page title, notes, steps, drawer body, options). Selection text is
//! the intersection of the drag region with those rects, so chrome (scrollbars,
//! borders, verb bars, dividers) is excluded by construction instead of by
//! pattern-matching glyphs after the fact. The selection is still purely
//! geometric: painted cells, not document ranges. While the button is held every
//! painted frame is kept row by row, each row under its place in the scrolling
//! content, so a drag that scrolled copies the rows it passed over in order, once
//! each, whatever their text.

use std::collections::BTreeMap;
use std::io::{self, Write};
use std::ops::Range;

use ratatui_core::buffer::{Buffer, CellWidth};
use ratatui_core::layout::{Position, Rect};
use ratatui_core::style::Modifier;
use ratatui_core::terminal::Frame;

use crate::ui::render::{QueueHitMap, RowPlace};

// ---------------------------------------------------------------------------
// Drag edge auto-scroll
// ---------------------------------------------------------------------------

/// Direction for drag auto-scroll.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum AutoScrollDirection {
    Up,
    Down,
}

/// Timer-driven auto-scroll while a text drag sits near a content edge.
///
/// Each idle tick scrolls by `speed` rows in `direction`. Pointer motion
/// recomputes the state; leaving the edge zone or ending the drag clears it.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct DragAutoScrollState {
    pub direction: AutoScrollDirection,
    /// Rows to scroll per tick.
    pub speed: u16,
}

/// Rows of near-edge interior that still arm auto-scroll.
const EDGE_THRESHOLD: u16 = 2;

/// Compute auto-scroll from the pointer row relative to a content area.
///
/// Returns `Some` when the pointer is above, below, or within [`EDGE_THRESHOLD`]
/// rows of the content boundary; `None` when it sits comfortably inside.
pub fn compute_autoscroll(mouse_row: u16, content_area: Rect) -> Option<DragAutoScrollState> {
    let top = content_area.y;
    let bottom = content_area.y.saturating_add(content_area.height);

    if content_area.height == 0 {
        return None;
    }

    if mouse_row < top.saturating_add(EDGE_THRESHOLD) {
        let distance = top.saturating_add(EDGE_THRESHOLD).saturating_sub(mouse_row);
        Some(DragAutoScrollState {
            direction: AutoScrollDirection::Up,
            speed: speed_for_distance(distance),
        })
    } else if mouse_row >= bottom.saturating_sub(EDGE_THRESHOLD) {
        let distance = mouse_row
            .saturating_sub(bottom.saturating_sub(EDGE_THRESHOLD))
            .saturating_add(1);
        Some(DragAutoScrollState {
            direction: AutoScrollDirection::Down,
            speed: speed_for_distance(distance),
        })
    } else {
        None
    }
}

fn speed_for_distance(distance: u16) -> u16 {
    match distance {
        0..=2 => 1,
        3..=5 => 2,
        6..=10 => 3,
        _ => 5,
    }
}

/// Left-button press → drag → release for board text selection.
///
/// Clicks are deferred until release so a real drag can copy without also firing
/// the Down-time peek/select path. Extracted from `run_board` so the transition
/// table is unit-testable without a live event loop.
#[derive(Debug, Default, Clone)]
pub struct DragSelectGesture {
    /// Down cell while a deferred click is still armed (`None` once a drag has area).
    pending_down: Option<Position>,
    /// Edge auto-scroll armed while a drag with area sits near the content edge.
    autoscroll: Option<DragAutoScrollState>,
    /// Last pointer row seen during an active drag (feeds idle ticks).
    last_drag_row: Option<u16>,
    /// The copyable rows painted since the press, by their place in the surface.
    seen: BTreeMap<RowPlace, SeenRow>,
    /// Width of the frames in `seen`: another width wraps the content into other rows.
    seen_width: usize,
}

/// One painted row and its copyable columns.
#[derive(Debug, Clone)]
struct SeenRow {
    row: FrameRow,
    spans: Vec<(u16, u16)>,
}

/// One phase of [`DragSelectGesture::handle`].
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum DragSelectPhase {
    Press,
    Move,
    Release,
}

/// What `run_board` should do after feeding a left-button phase.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum DragSelectOutcome {
    /// Event consumed; do not dispatch a board click.
    Continue,
    /// Selection has area — copy from the painted frame snapshot.
    Copy,
    /// Bare click — dispatch at the original Down cell.
    Click(Position),
}

impl DragSelectGesture {
    pub fn new() -> Self {
        Self::default()
    }

    /// Abandon a deferred click (e.g. a key pressed while the button is held).
    pub fn clear(&mut self) {
        self.pending_down = None;
        self.autoscroll = None;
        self.last_drag_row = None;
        self.seen.clear();
    }

    /// Whether edge auto-scroll is armed and needs short idle ticks.
    pub fn has_autoscroll(&self) -> bool {
        self.autoscroll.is_some()
    }

    /// Current auto-scroll state, if any.
    pub fn autoscroll(&self) -> Option<DragAutoScrollState> {
        self.autoscroll
    }

    pub fn last_drag_row(&self) -> Option<u16> {
        self.last_drag_row
    }

    /// Keep a frame painted while the button is held, so its rows can still be copied once
    /// they scroll away. A row painted again replaces what it held.
    pub fn record_frame(&mut self, rows: Vec<FrameRow>, hits: &QueueHitMap) {
        let width = rows.first().map_or(0, FrameRow::width);
        if width != self.seen_width {
            self.seen.clear();
            self.seen_width = width;
        }
        // Rows outside the scrolling part belong to the latest frame alone.
        self.seen
            .retain(|place, _| matches!(place, RowPlace::Scrolled(_)));
        for (y, row) in rows.into_iter().enumerate() {
            let y = y as u16;
            let place = hits.place_of(y);
            let spans = copyable_spans(&hits.copyable, y);
            if spans.is_empty() {
                self.seen.remove(&place);
            } else {
                self.seen.insert(place, SeenRow { row, spans });
            }
        }
    }

    /// The text between a drag's two `ends` ([`crate::ui::board::BoardModel::selection_ends`]),
    /// from the frames kept since the press. `hits` is the last of those frames.
    ///
    /// Each covered row contributes its cells between the selection edges (the first row from
    /// its start column onward, the last up to its end column, rows between them whole), and
    /// rows join with newlines. Only cells inside the painters' declared `copyable` rects are
    /// taken, so chrome never reaches the clipboard. Every line is trimmed on both ends: tsk
    /// paints rows with a chrome gutter, and painted padding is never part of what a drag meant
    /// to copy. Empty rows drop entirely. `None` when the region covers no copyable text.
    pub fn copied_text(&self, ends: [(u16, RowPlace); 2], hits: &QueueHitMap) -> Option<String> {
        let [(ax, anchor), (hx, head)] = ends;
        let ((x0, first), (x1, last)) = if (anchor, ax) <= (head, hx) {
            ((ax, anchor), (hx, head))
        } else {
            ((hx, head), (ax, anchor))
        };
        // The pointer rests on a fixed row past the scrolling part: the drag ends at the rows
        // in view there, not at others that scrolled out past that edge earlier.
        let in_view = |place: RowPlace| match (place, hits.scrolled) {
            (RowPlace::Scrolled(row), Some(rows)) => match head {
                RowPlace::Above(_) => row >= rows.first,
                RowPlace::Below(_) => row < rows.first + usize::from(rows.area.height),
                RowPlace::Scrolled(_) => true,
            },
            _ => true,
        };
        let lines: Vec<String> = self
            .seen
            .range(first..=last)
            .filter(|(place, _)| in_view(**place))
            .map(|(place, seen)| {
                let start = if *place == first { x0 } else { 0 };
                let end = if *place == last { x1 } else { u16::MAX };
                seen.text_between(start, end)
            })
            .filter(|line| !line.is_empty())
            .collect();
        (!lines.is_empty()).then(|| lines.join("\n"))
    }

    /// Recompute auto-scroll from the pointer row and content area.
    ///
    /// Only arms when a drag already has area; otherwise clears.
    pub fn update_autoscroll(
        &mut self,
        mouse_row: u16,
        content_area: Rect,
        selection_has_area: bool,
    ) {
        self.last_drag_row = Some(mouse_row);
        if selection_has_area {
            self.autoscroll = compute_autoscroll(mouse_row, content_area);
        } else {
            self.autoscroll = None;
        }
    }

    /// Feed one left-button phase.
    ///
    /// For `Press` / `Move`, `selection` is the model selection *after* the caller
    /// applied `begin_mouse_press` / `drag_text_selection`. For `Release`, it is the
    /// selection after synthesizing a final drag from the release cell when the host
    /// omitted intermediate Drag events.
    pub fn handle(
        &mut self,
        phase: DragSelectPhase,
        position: Position,
        selection: Option<TextSelection>,
    ) -> DragSelectOutcome {
        match phase {
            DragSelectPhase::Press => {
                self.pending_down = Some(position);
                self.autoscroll = None;
                self.last_drag_row = Some(position.y);
                self.seen.clear();
                DragSelectOutcome::Continue
            }
            DragSelectPhase::Move => {
                self.last_drag_row = Some(position.y);
                if selection.is_some_and(|sel| sel.has_area()) {
                    self.pending_down = None;
                } else {
                    self.autoscroll = None;
                }
                DragSelectOutcome::Continue
            }
            DragSelectPhase::Release => {
                self.autoscroll = None;
                self.last_drag_row = None;
                if selection.is_some_and(|sel| sel.has_area()) {
                    self.pending_down = None;
                    DragSelectOutcome::Copy
                } else if let Some(down) = self.pending_down.take() {
                    DragSelectOutcome::Click(down)
                } else {
                    DragSelectOutcome::Continue
                }
            }
        }
    }
}

/// A drag-selected screen region: where the press landed and where the drag sits.
///
/// `anchor` is the press cell, `head` the latest drag cell; either may end up
/// visually first. Both are frame cells (column, row), not document offsets.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct TextSelection {
    pub anchor: Position,
    pub head: Position,
}

impl TextSelection {
    pub fn new(anchor: Position, head: Position) -> Self {
        Self { anchor, head }
    }

    /// The region ordered so it can be walked top-left to bottom-right.
    pub fn normalized(&self) -> (u16, u16, u16, u16) {
        let (ax, ay) = (self.anchor.x, self.anchor.y);
        let (hx, hy) = (self.head.x, self.head.y);
        if (ay, ax) <= (hy, hx) {
            (ax, ay, hx, hy)
        } else {
            (hx, hy, ax, ay)
        }
    }

    /// Whether the drag has covered enough cells to count as a selection.
    ///
    /// A single-cell wobble (`anchor` adjacent to `head`) stays a click: hosts often
    /// deliver one pixel of motion between Down and Up. Chebyshev distance ≥ 2
    /// (two steps in any direction, including diagonal) is the copy threshold.
    pub fn has_area(&self) -> bool {
        let dx = self.anchor.x.abs_diff(self.head.x);
        let dy = self.anchor.y.abs_diff(self.head.y);
        dx.max(dy) >= 2
    }
}

/// One painted row, kept so it can be cut at any cell.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct FrameRow {
    /// Each glyph once, left to right.
    text: String,
    /// The bytes of `text` each cell shows. The cells a wide glyph covers all name that glyph.
    cells: Vec<Range<usize>>,
}

impl FrameRow {
    /// The row as it reads on screen.
    pub fn text(&self) -> &str {
        &self.text
    }

    /// How many cells the row has.
    pub fn width(&self) -> usize {
        self.cells.len()
    }

    /// The glyphs any part of which sits in columns `from..=to`: a wide one whole, and a
    /// letter with the accents painted on it.
    fn cut(&self, from: u16, to: u16) -> &str {
        let Some(last) = self.cells.len().checked_sub(1) else {
            return "";
        };
        let (from, to) = (usize::from(from), usize::from(to).min(last));
        if from > to {
            return "";
        }
        &self.text[self.cells[from].start..self.cells[to].end]
    }
}

/// The painted frame, one [`FrameRow`] per screen row.
///
/// A wide glyph is painted in its first cell and hides the ones after it, whatever those still
/// hold, so they add no text. Width is measured as the painter measures it.
pub fn frame_rows(buffer: &Buffer) -> Vec<FrameRow> {
    let area = buffer.area;
    (area.top()..area.bottom())
        .map(|y| {
            let mut row = FrameRow::default();
            let mut covered = 0u16;
            for x in area.left()..area.right() {
                if covered > 0 {
                    covered -= 1;
                    let glyph = row.cells.last().cloned().unwrap_or_default();
                    row.cells.push(glyph);
                    continue;
                }
                let symbol = buffer[(x, y)].symbol();
                let start = row.text.len();
                row.text
                    .push_str(if symbol.is_empty() { " " } else { symbol });
                row.cells.push(start..row.text.len());
                covered = symbol.cell_width().saturating_sub(1);
            }
            row
        })
        .collect()
}

impl SeenRow {
    /// The row's copyable text in columns `start..=end`, each region trimmed.
    fn text_between(&self, start: u16, end: u16) -> String {
        self.spans
            .iter()
            .filter(|(from, to)| *from.max(&start) <= *to.min(&end))
            .map(|(from, to)| self.row.cut(*from.max(&start), *to.min(&end)).trim())
            .filter(|piece| !piece.is_empty())
            .collect::<Vec<_>>()
            .join(" ")
    }
}

/// The copyable column spans covering one row, merged and in paint order.
///
/// Overlapping or adjacent spans coalesce; truly disjoint spans stay
/// separate and join with a space at copy time, so two side-by-side content
/// regions on one painted row do not invent the chrome between them.
fn copyable_spans(copyable: &[Rect], y: u16) -> Vec<(u16, u16)> {
    let mut spans: Vec<(u16, u16)> = copyable
        .iter()
        .filter(|area| {
            area.width > 0
                && area.height > 0
                && y >= area.y
                && y < area.y.saturating_add(area.height)
        })
        .map(|area| (area.x, area.x.saturating_add(area.width.saturating_sub(1))))
        .collect();
    spans.sort_by_key(|(start, _)| *start);
    let mut merged: Vec<(u16, u16)> = Vec::new();
    for (start, end) in spans {
        match merged.last_mut() {
            Some((_, last_end)) if start <= last_end.saturating_add(1) => {
                *last_end = (*last_end).max(end);
            }
            _ => merged.push((start, end)),
        }
    }
    merged
}

/// Reverse-highlight the cells a selection covers, clipped to `copyable`.
///
/// Geometry matches [`DragSelectGesture::copied_text`]: first/last rows use the drag edges, interior
/// rows span their copyable columns. Chrome outside those rects (peek `│` gutter,
/// glyphs, meta) stays unhighlighted — the same content bounds the copy path
/// uses, rather than painting full terminal rows.
pub fn paint_selection(frame: &mut Frame<'_>, selection: &TextSelection, copyable: &[Rect]) {
    if !selection.has_area() {
        return;
    }
    let (x0, y0, x1, y1) = selection.normalized();
    let area = frame.area();
    let buffer = frame.buffer_mut();
    for y in y0..=y1 {
        if y >= area.height {
            break;
        }
        let start = if y == y0 { x0 } else { 0 };
        let end = if y == y1 { x1 } else { u16::MAX };
        for (span_start, span_end) in copyable_spans(copyable, y) {
            let from = span_start.max(start);
            let to = span_end.min(end).min(area.width.saturating_sub(1));
            if from > to {
                continue;
            }
            // Starting on a wide glyph's second half selects the glyph, as the copy does.
            let from = match from.checked_sub(1) {
                Some(before) if buffer[(before, y)].symbol().cell_width() > 1 => {
                    before.max(span_start)
                }
                _ => from,
            };
            for x in from..=to {
                let cell = &mut buffer[(x, y)];
                let style = cell.style().add_modifier(Modifier::REVERSED);
                cell.set_style(style);
            }
        }
    }
}

/// The OSC 52 sequence that sets the system clipboard to `text`.
///
/// The terminal (or host multiplexer that understands OSC 52) performs the
/// actual copy; terminals without OSC 52 support ignore it silently.
pub fn osc52_clipboard(text: &str) -> String {
    format!("\u{1b}]52;c;{}\u{7}", base64_encode(text.as_bytes()))
}

/// Generous ceiling so a pathological drag cannot flood the terminal with a
/// multi-megabyte OSC payload.
pub const COPY_MAX_CHARS: usize = 100_000;

/// Hand `text` to the system clipboard via OSC 52.
///
/// Returns `false` when the payload exceeds [`COPY_MAX_CHARS`] or stdout write
/// fails.
pub fn copy_to_clipboard(text: &str) -> bool {
    if text.chars().count() > COPY_MAX_CHARS {
        return false;
    }
    let mut out = io::stdout();
    write!(out, "{}", osc52_clipboard(text)).is_ok() && out.flush().is_ok()
}

pub use crate::text::base64_encode;

#[cfg(test)]
mod tests {
    use super::*;

    fn pos(x: u16, y: u16) -> Position {
        Position::new(x, y)
    }

    /// What releasing a drag over `rows` copies, painted as the board paints them.
    fn selection_text(rows: &[String], copyable: &[Rect], sel: &TextSelection) -> Option<String> {
        let width = rows.iter().map(|row| crate::ui::display_width(row)).max();
        let area = Rect::new(0, 0, width.unwrap_or(0) as u16, rows.len() as u16);
        let mut buffer = Buffer::empty(area);
        for (y, row) in rows.iter().enumerate() {
            let line = ratatui_core::text::Line::from(row.as_str());
            crate::ui::render::paint_line_in(
                &mut buffer,
                Rect::new(0, y as u16, area.width, 1),
                &line,
            );
        }
        let hits = QueueHitMap {
            copyable: copyable.to_vec(),
            ..QueueHitMap::default()
        };
        let mut gesture = DragSelectGesture::new();
        gesture.record_frame(frame_rows(&buffer), &hits);
        let end = |at: Position| (at.x, hits.place_of(at.y));
        sel.has_area()
            .then(|| gesture.copied_text([end(sel.anchor), end(sel.head)], &hits))
            .flatten()
    }

    #[test]
    fn osc52_wraps_base64_payload() {
        let text = "hello";
        let seq = osc52_clipboard(text);
        assert!(seq.starts_with("\u{1b}]52;c;"));
        assert!(seq.ends_with('\u{7}'));
        assert!(seq.contains(&base64_encode(text.as_bytes())));
        let seq = osc52_clipboard("foo");
        assert_eq!(seq, format!("\u{1b}]52;c;{}\u{7}", base64_encode(b"foo")));
    }

    #[test]
    fn reverse_drag_reads_the_same_text() {
        let rows = vec!["hello world something".to_string()];
        let copyable = [Rect::new(0, 0, 21, 1)];
        let sel = TextSelection::new(pos(0, 0), pos(10, 0));
        assert_eq!(
            selection_text(&rows, &copyable, &sel).as_deref(),
            Some("hello world")
        );
        // Reversed drag direction reads the same.
        let rev = TextSelection::new(pos(10, 0), pos(0, 0));
        assert_eq!(
            selection_text(&rows, &copyable, &rev).as_deref(),
            Some("hello world")
        );
    }

    #[test]
    fn multi_line_selection_joins_with_newlines() {
        let rows = vec![
            "alpha     ".to_string(),
            "bravo     ".to_string(),
            "charlie   ".to_string(),
        ];
        let copyable = [Rect::new(0, 0, 10, 3)];
        let sel = TextSelection::new(pos(0, 0), pos(5, 2));
        assert_eq!(
            selection_text(&rows, &copyable, &sel).as_deref(),
            Some("alpha\nbravo\ncharli")
        );
    }

    #[test]
    fn interior_rows_are_taken_whole_within_copyable() {
        let rows = vec![
            "abcdefghij".to_string(),
            "0123456789".to_string(),
            "ABCDEFGHIJ".to_string(),
        ];
        let copyable = [Rect::new(0, 0, 10, 3)];
        let sel = TextSelection::new(pos(3, 0), pos(2, 2));
        assert_eq!(
            selection_text(&rows, &copyable, &sel).as_deref(),
            Some("defghij\n0123456789\nABC")
        );
    }

    #[test]
    fn undeclared_chrome_columns_never_reach_the_copy() {
        // Glyph / meta sit outside the declared content rect; painters push
        // only the content columns, so a drag to the frame edge leaves it behind.
        let rows = vec!["▸ title here          meta".to_string()];
        let copyable = [
            // title content starts after the glyph column
            Rect::new(2, 0, 14, 1),
        ];
        let sel = TextSelection::new(pos(0, 0), pos(25, 0));
        assert_eq!(
            selection_text(&rows, &copyable, &sel).as_deref(),
            Some("title here")
        );
    }

    #[test]
    fn leading_and_trailing_padding_trim_off() {
        // Gutter spaces inside the selection but outside the trimmed content
        // is outside the declared content rect, whichever edge the drag entered.
        let rows = vec![
            "  notes line one                                   ".to_string(),
            "  notes line two                                   ".to_string(),
        ];
        let copyable = [Rect::new(2, 0, 44, 2)];
        let sel = TextSelection::new(pos(0, 0), pos(50, 1));
        assert_eq!(
            selection_text(&rows, &copyable, &sel).as_deref(),
            Some("notes line one\nnotes line two")
        );
    }

    #[test]
    fn disjoint_copyable_spans_on_one_row_join_with_a_space() {
        let rows = vec!["left        right".to_string()];
        let copyable = [Rect::new(0, 0, 4, 1), Rect::new(12, 0, 5, 1)];
        let sel = TextSelection::new(pos(0, 0), pos(20, 0));
        assert_eq!(
            selection_text(&rows, &copyable, &sel).as_deref(),
            Some("left right")
        );
    }

    #[test]
    fn rows_outside_any_copyable_rect_copy_nothing() {
        let rows = vec![
            "chrome".to_string(),
            "content!".to_string(),
            "more".to_string(),
        ];
        let copyable = [Rect::new(0, 1, 8, 1)];
        let sel = TextSelection::new(pos(0, 0), pos(5, 2));
        assert_eq!(
            selection_text(&rows, &copyable, &sel).as_deref(),
            Some("content!")
        );
    }

    #[test]
    fn empty_rows_inside_the_drag_drop_out() {
        let rows = vec![
            "first line".to_string(),
            "          ".to_string(),
            "third line".to_string(),
        ];
        let copyable = [Rect::new(0, 0, 19, 3)];
        let sel = TextSelection::new(pos(0, 0), pos(9, 2));
        assert_eq!(
            selection_text(&rows, &copyable, &sel).as_deref(),
            Some("first line\nthird line")
        );
        // A drag that only covers the blank middle yields nothing.
        let sel = TextSelection::new(pos(0, 1), pos(5, 1));
        assert_eq!(selection_text(&rows, &copyable, &sel).as_deref(), None);
    }

    #[test]
    fn one_cell_wobble_is_not_a_selection() {
        assert!(!TextSelection::new(pos(5, 5), pos(5, 5)).has_area());
        assert!(!TextSelection::new(pos(5, 5), pos(6, 5)).has_area());
        assert!(!TextSelection::new(pos(5, 5), pos(5, 6)).has_area());
        assert!(!TextSelection::new(pos(5, 5), pos(6, 6)).has_area());
        assert!(TextSelection::new(pos(5, 5), pos(7, 5)).has_area());
        assert!(TextSelection::new(pos(5, 5), pos(5, 7)).has_area());
    }

    #[test]
    fn drag_select_gesture_defers_click_until_real_drag_or_release() {
        let mut g = DragSelectGesture::new();
        let down = pos(3, 4);
        assert_eq!(
            g.handle(DragSelectPhase::Press, down, None),
            DragSelectOutcome::Continue
        );
        // One-cell wobble: still a click.
        let wobble = TextSelection::new(down, pos(4, 4));
        assert_eq!(
            g.handle(DragSelectPhase::Move, pos(4, 4), Some(wobble)),
            DragSelectOutcome::Continue
        );
        assert_eq!(
            g.handle(DragSelectPhase::Release, pos(4, 4), Some(wobble)),
            DragSelectOutcome::Click(down)
        );

        let mut g = DragSelectGesture::new();
        assert_eq!(
            g.handle(DragSelectPhase::Press, down, None),
            DragSelectOutcome::Continue
        );
        let drag = TextSelection::new(down, pos(8, 4));
        assert_eq!(
            g.handle(DragSelectPhase::Move, pos(8, 4), Some(drag)),
            DragSelectOutcome::Continue
        );
        assert_eq!(
            g.handle(DragSelectPhase::Release, pos(8, 4), Some(drag)),
            DragSelectOutcome::Copy
        );

        let mut g = DragSelectGesture::new();
        let _ = g.handle(DragSelectPhase::Press, down, None);
        g.clear();
        assert_eq!(
            g.handle(
                DragSelectPhase::Release,
                down,
                Some(TextSelection::new(down, down))
            ),
            DragSelectOutcome::Continue
        );
    }

    #[test]
    fn paint_selection_stays_inside_copyable_not_gutter() {
        use ratatui_core::backend::TestBackend;
        use ratatui_core::style::Modifier;
        use ratatui_core::terminal::Terminal;

        // Peek-shaped layout: columns 0..5 are `    │ ` chrome; content starts at 6.
        let copyable = [Rect::new(6, 0, 14, 3)];
        let sel = TextSelection::new(pos(8, 0), pos(12, 2));
        let mut terminal = Terminal::new(TestBackend::new(20, 4)).expect("terminal");
        terminal
            .draw(|frame| {
                paint_selection(frame, &sel, &copyable);
            })
            .expect("draw");
        let buffer = terminal.backend().buffer();
        for y in 0..=2 {
            for x in 0..6 {
                assert!(
                    !buffer[(x, y)].modifier.contains(Modifier::REVERSED),
                    "gutter cell ({x},{y}) must not reverse-highlight"
                );
            }
        }
        // Interior row: full copyable span is highlighted (line-oriented within content).
        for x in 6..=19 {
            assert!(
                buffer[(x, 1)].modifier.contains(Modifier::REVERSED),
                "content cell ({x},1) should reverse-highlight"
            );
        }
        // First row: only from drag start (8) through copyable end.
        assert!(!buffer[(6, 0)].modifier.contains(Modifier::REVERSED));
        assert!(buffer[(8, 0)].modifier.contains(Modifier::REVERSED));
        // Last row: only through drag end (12).
        assert!(buffer[(12, 2)].modifier.contains(Modifier::REVERSED));
        assert!(!buffer[(13, 2)].modifier.contains(Modifier::REVERSED));
    }

    #[test]
    fn bare_click_and_blank_cells_copy_nothing() {
        let rows = vec!["hello".to_string()];
        let copyable = [Rect::new(0, 0, 5, 1)];
        assert_eq!(
            selection_text(&rows, &copyable, &TextSelection::new(pos(2, 0), pos(2, 0))),
            None
        );
        let blank = vec!["     ".to_string()];
        assert_eq!(
            selection_text(&blank, &copyable, &TextSelection::new(pos(1, 0), pos(3, 0))),
            None
        );
    }

    #[test]
    fn selection_with_no_overlap_of_copyable_is_none() {
        let rows = vec!["hello".to_string()];
        let copyable = [Rect::new(0, 0, 5, 1)];
        // Drag entirely past the copyable rect.
        let sel = TextSelection::new(pos(10, 0), pos(12, 0));
        assert_eq!(selection_text(&rows, &copyable, &sel), None);
    }

    #[test]
    fn base64_encode_pads_short_inputs() {
        assert_eq!(base64_encode(b"f"), "Zg==");
        assert_eq!(base64_encode(b"fo"), "Zm8=");
        assert_eq!(base64_encode(b"foo"), "Zm9v");
        let rows = vec!["abcd".to_string()];
        let copyable = [Rect::new(0, 0, 4, 1)];
        let sel = TextSelection::new(pos(0, 0), pos(3, 0));
        assert_eq!(
            selection_text(&rows, &copyable, &sel).as_deref(),
            Some("abcd")
        );
        // Partial inclusive end (two cells apart so it clears the wobble threshold).
        let sel = TextSelection::new(pos(0, 0), pos(2, 0));
        assert_eq!(
            selection_text(&rows, &copyable, &sel).as_deref(),
            Some("abc")
        );
    }

    #[test]
    fn autoscroll_arms_near_edges_and_clears_inside() {
        let area = Rect::new(0, 10, 40, 20);
        assert!(compute_autoscroll(20, area).is_none());
        let up = compute_autoscroll(11, area).expect("near top");
        assert_eq!(up.direction, AutoScrollDirection::Up);
        assert_eq!(up.speed, 1);
        let down = compute_autoscroll(28, area).expect("near bottom");
        assert_eq!(down.direction, AutoScrollDirection::Down);
        let far = compute_autoscroll(5, area).expect("above");
        assert!(far.speed >= 2);
    }

    #[test]
    fn gesture_autoscroll_only_while_selection_has_area() {
        let mut g = DragSelectGesture::new();
        let area = Rect::new(0, 0, 40, 20);
        g.update_autoscroll(0, area, false);
        assert!(!g.has_autoscroll());
        g.update_autoscroll(0, area, true);
        assert!(g.has_autoscroll());
        let _ = g.handle(DragSelectPhase::Release, pos(0, 0), None);
        assert!(!g.has_autoscroll());
    }
}
