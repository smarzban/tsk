//! Queue Board Renderer: mono painters and full-frame queue chrome.
//!
//! Pure helpers that take geometry + row content → ratatui `Line`/`Span` using only
//! `Modifier::{BOLD, DIM, UNDERLINED, REVERSED}`, plus [`draw_queue_frame`] for the
//! the deck-only board skeleton.

mod chrome;
mod frame;
mod header_verbs;
mod list;
mod list_build;
mod overlays;
mod primitives;
mod projects_index;
mod row;
mod task_page;
mod types;

#[cfg(test)]
mod age_change_tests;
#[cfg(test)]
mod put_line_tests;
#[cfg(test)]
mod tests;

use std::path::Path;
use std::sync::Arc;
use std::time::{Duration, SystemTime};

use ratatui_core::buffer::Buffer;
use ratatui_core::style::{Color, Modifier, Style};

use super::tier::TierGeometry;
use crate::domain::{HumanStatus, Task};

pub(crate) use self::chrome::bottom_input_geometry;
pub use self::frame::{
    draw_project_preview_frame, draw_queue_footer, draw_queue_frame,
    draw_queue_frame_without_selector, draw_rail_frame, draw_task_column, has_bottom_input,
    task_header_title_room, StatusHint, TaskColumnHeader,
};
#[cfg(test)]
pub(crate) use self::list::with_full_list_build;
pub use self::list::HIDDEN_MESSAGE_MARKER;
pub(crate) use self::overlays::{form_verb_items, QUICK_ADD_VERBS};
pub use self::overlays::{AfterPickerPaint, CleanupCardLine, CleanupLayout, CleanupTitle};
pub use self::primitives::paint_bounded_line;
pub(crate) use self::primitives::{
    bordered_inner, draw_bordered_box, paint_line_in, paint_paragraph,
};
#[cfg(test)]
pub(crate) use self::row::FrameLinks;
pub use self::row::{
    after_peek_lines, assignee_handle, before_numbers, live_line, paint_labelled_task_row_lines,
    paint_task_row_lines, row_live_line, row_step_label, row_wait_label, status_line,
    step_progress_label, waiting_after, TaskRowLine, TaskRowPaint,
};
pub use self::task_page::{
    page_content_layout, task_column_layout, task_column_layout_with_meta,
    task_page_layout_with_meta, PageContentLayout, TaskPageLayout,
};
pub use self::types::{
    BlockCardPaint, BlockPageRow, BlockRowKind, BoardSurface, BottomInputSlot, FormDropdown,
    InlineStepEditor, LayoutPaint, NavChipKind, NavChipPaint, NavPaint, PaletteCommandRow,
    PickerTabsPaint, QueueFrameModel, QueueHit, QueueHitMap, QueueHitTarget, QueueOverlay,
    RowReplyPaint, StepView, VerbEntry, COMMANDS_VERB,
};
pub(crate) use super::display_width;

/// Cells reserved by every field label (`" title "`, `" notes "`, `" scope "`): all
/// three are built to the same width so the field column lines up across rows.
pub(crate) const EDIT_FIELD_LABEL_WIDTH: u16 = 9;

/// Cells left for a field's text after its label, at the frame's actual paint width.
///
/// This is the width the board must window the draft to *before* handing it to the
/// overlay: painting re-truncates from the head with `present_line`, which has no cursor
/// context, so a window computed against any other width detaches the cursor from what is
/// actually on screen.
pub(crate) fn editor_field_width(geo: &TierGeometry) -> usize {
    (geo.row_width as usize).saturating_sub(EDIT_FIELD_LABEL_WIDTH as usize)
}

/// Rows an open title/notes/capture editor may paint from `viewport_top` without writing
/// into the rule, status, or verb chrome below it.
pub(crate) fn editor_row_budget(geo: &TierGeometry) -> u16 {
    let top = geo.viewport_top;
    let mut limit = geo.height;
    for row in [geo.rule_row, geo.status_row, geo.verb_row]
        .into_iter()
        .flatten()
    {
        limit = limit.min(row);
    }
    limit.saturating_sub(top).max(1)
}

/// Modifiers allowed on the queue surfaces.
pub const MONO_MODIFIERS: Modifier = Modifier::BOLD
    .union(Modifier::DIM)
    .union(Modifier::UNDERLINED)
    .union(Modifier::REVERSED);

/// Style with only the allowed mono modifiers; never sets fg/bg.
pub fn mono_style(modifier: Modifier) -> Style {
    Style::default().add_modifier(modifier.intersection(MONO_MODIFIERS))
}

pub fn style_plain() -> Style {
    Style::default()
}

pub fn style_bold() -> Style {
    mono_style(Modifier::BOLD)
}

/// Heading body: bold and underlined, so it does not collapse into `**strong**`.
pub fn style_heading() -> Style {
    mono_style(Modifier::BOLD.union(Modifier::UNDERLINED))
}

pub fn style_dim() -> Style {
    mono_style(Modifier::DIM)
}

pub fn style_underline() -> Style {
    mono_style(Modifier::UNDERLINED)
}

pub fn style_reverse() -> Style {
    mono_style(Modifier::REVERSED)
}

pub fn style_reverse_dim() -> Style {
    mono_style(Modifier::REVERSED.union(Modifier::DIM))
}

pub fn style_reverse_bold() -> Style {
    mono_style(Modifier::REVERSED.union(Modifier::BOLD))
}

/// Drop any color from a style and keep only mono modifiers.
pub fn strip_color(style: Style) -> Style {
    let mut cleaned =
        Style::default().add_modifier(style.add_modifier.intersection(MONO_MODIFIERS));
    if !style.sub_modifier.is_empty() {
        cleaned = cleaned.remove_modifier(style.sub_modifier.intersection(MONO_MODIFIERS));
    }
    cleaned
}

/// Panic if `text` contains ANSI SGR foreground/background/palette color codes.
///
/// Bold (1), dim (2), underline (4), reverse (7), reset (0), and their off codes
/// are allowed. Intended for golden-frame scans.
pub fn assert_no_color_sgr(text: &str) {
    if let Some(hit) = find_color_sgr(text) {
        panic!("AC-13: forbidden SGR color sequence in frame: {hit:?}");
    }
}

/// Panic if any cell carries a non-reset color or a modifier outside the mono set.
pub fn assert_buffer_mono(buffer: &Buffer) {
    let area = buffer.area;
    for y in area.top()..area.bottom() {
        for x in area.left()..area.right() {
            let cell = &buffer[(x, y)];
            assert!(
                cell.fg == Color::Reset,
                "AC-13: cell ({x},{y}) has fg color {:?}",
                cell.fg
            );
            assert!(
                cell.bg == Color::Reset,
                "AC-13: cell ({x},{y}) has bg color {:?}",
                cell.bg
            );
            let extra = cell.modifier.difference(MONO_MODIFIERS);
            assert!(
                extra.is_empty(),
                "AC-13: cell ({x},{y}) has non-mono modifiers {extra:?}"
            );
        }
    }
}

/// The glyph a review check paints with: open `○`, passed `✓`, failed `✗`.
pub fn check_glyph(state: crate::domain::CheckState) -> &'static str {
    match state {
        crate::domain::CheckState::Open => "○",
        crate::domain::CheckState::Passed => "✓",
        crate::domain::CheckState::Failed => "✗",
    }
}

/// Status glyph for a human status (the: static; no agent spin).
pub fn status_glyph(status: HumanStatus) -> &'static str {
    match status {
        HumanStatus::Open => "◌",
        HumanStatus::Ready => "○",
        HumanStatus::Started => "●",
        HumanStatus::Blocked => "■",
        HumanStatus::Review => "▲",
        HumanStatus::Done => "✓",
    }
}

/// Glyph for a task blocked on another task or on something other than you.
pub const BLOCKED_ELSEWHERE_GLYPH: &str = "□";

/// Glyph for a task in review on an agent or on something other than you.
pub const REVIEW_ELSEWHERE_GLYPH: &str = "△";

/// Status glyph derived only from durable task state. `tasks` is the board's task slice: a
/// block on a task that is done or gone waits on you again, so it paints like one on you.
pub fn task_status_glyph(task: &Task, tasks: &[Arc<Task>]) -> &'static str {
    use crate::ui::queue::{block_wait, BlockWait};
    let elsewhere = block_wait(task, tasks) == Some(BlockWait::Elsewhere);
    if task.status == HumanStatus::Blocked && elsewhere {
        BLOCKED_ELSEWHERE_GLYPH
    } else if task.status == HumanStatus::Review
        && elsewhere
        && task.block.as_ref().is_some_and(|block| block.is_review())
    {
        REVIEW_ELSEWHERE_GLYPH
    } else if task.status == HumanStatus::Started
        && task
            .dispatch
            .as_ref()
            .is_some_and(|dispatch| !dispatch.cleaned)
    {
        "◉"
    } else {
        status_glyph(task.status)
    }
}

pub(crate) fn format_age(now: SystemTime, then: SystemTime) -> String {
    let age = now.duration_since(then).unwrap_or_default();
    let secs = age.as_secs();
    note_age_change(age);
    if secs < 60 {
        format!("{secs}s")
    } else if secs < 3600 {
        format!("{}m", secs / 60)
    } else if secs < 86400 {
        format!("{}h", secs / 3600)
    } else {
        format!("{}d", secs / 86400)
    }
}

thread_local! {
    /// The soonest moment an age painted since the last [`take_age_change`] reads differently.
    static NEXT_AGE_CHANGE: std::cell::Cell<Option<std::time::Instant>> =
        const { std::cell::Cell::new(None) };
}

/// Record when `age`, as [`format_age`] prints it, next changes: the next second under a
/// minute, the next whole minute under an hour, and so on.
fn note_age_change(age: Duration) {
    let secs = age.as_secs();
    let unit = match secs {
        0..60 => 1,
        60..3600 => 60,
        3600..86400 => 3600,
        _ => 86400,
    };
    let next = Duration::from_secs((secs / unit + 1) * unit);
    let at = std::time::Instant::now() + next.saturating_sub(age);
    NEXT_AGE_CHANGE.with(|cell| {
        if cell.get().is_none_or(|soonest| at < soonest) {
            cell.set(Some(at));
        }
    });
}

/// Take the soonest moment a painted age changes, clearing it for the next frame. The board
/// loop repaints an idle frame then, so `5s` keeps counting without a paint every tick.
pub(crate) fn take_age_change() -> Option<std::time::Instant> {
    NEXT_AGE_CHANGE.with(std::cell::Cell::take)
}

pub(crate) fn short_project(path: &str) -> &str {
    Path::new(path)
        .file_name()
        .and_then(|s| s.to_str())
        .filter(|s| !s.is_empty())
        .unwrap_or(path)
}

/// Find the first forbidden color SGR sequence in `text`, if any.
fn find_color_sgr(text: &str) -> Option<String> {
    let bytes = text.as_bytes();
    let mut i = 0;
    while i < bytes.len() {
        if bytes[i] == 0x1b && i + 1 < bytes.len() && bytes[i + 1] == b'[' {
            let start = i;
            i += 2;
            let params_at = i;
            while i < bytes.len() {
                let b = bytes[i];
                if b.is_ascii_alphabetic() || b == b'~' {
                    let cmd = b;
                    let params = &text[params_at..i];
                    i += 1;
                    if cmd == b'm' && sgr_params_contain_color(params) {
                        return Some(text[start..i].to_string());
                    }
                    break;
                }
                i += 1;
            }
        } else {
            i += 1;
        }
    }
    None
}

fn sgr_params_contain_color(params: &str) -> bool {
    if params.is_empty() || params.chars().all(|c| c == ';') {
        return false; // ESC[m / empty segments == reset
    }
    for raw in params.split(';').filter(|p| !p.is_empty()) {
        let code: u32 = match raw.parse() {
            Ok(n) => n,
            Err(_) => return true, // unparseable: treat as unsafe
        };
        match code {
            // reset / mono intensity / underline / reverse and their offs,
            // including resets to default fg/bg/underline color.
            0 | 1 | 2 | 4 | 7 | 22 | 24 | 27 | 39 | 49 | 59 => {}
            // classic/bright fg/bg and extended color selectors
            30..=38 | 40..=48 | 58 | 90..=107 => return true,
            // italic / blink / hidden / strike etc. are outside the mono set
            _ => return true,
        }
    }
    false
}
