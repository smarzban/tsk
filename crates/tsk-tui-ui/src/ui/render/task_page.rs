//! Task-page layout calculation, body painter, scrollbar, and inline form dropdown.

use ratatui_core::layout::Rect;
use ratatui_core::style::{Modifier, Style};
use ratatui_core::terminal::Frame;
use ratatui_core::text::{Line, Span};
use uuid::Uuid;

use crate::ui::capture::CaptureField;
use crate::ui::edit::place_edit_cursor_at;
use crate::ui::tier::TierGeometry;
use crate::ui::{display_width, present_line, scrollbar};

use super::list::full_list_build;
use super::primitives::{clear_area, paint_bounded_line, put_line, put_line_at};
use super::types::{
    local_rect, BlockPageRow, BlockRowKind, FormDropdown, InlineStepEditor, QueueHitMap,
    QueueHitTarget, ScrolledRows, StepView,
};
use super::{style_bold, style_dim, style_plain};

/// The task page's fixed frame: header, divider, and meta footer surround one
/// scrollable content viewport. Notes and steps flow through that viewport together.
pub struct TaskPageLayout {
    /// First row the page must not paint (the lowest chrome row, or the frame height).
    pub bottom: u16,
    pub title_y: u16,
    pub divider_y: Option<u16>,
    pub notes_y: u16,
    pub notes_rows: u16,
    pub meta_y: Option<u16>,
}

/// A shared page-content flow: steps follow the notes with two blank rows between
/// them, and the whole resulting stream scrolls.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct PageContentLayout {
    pub steps_start: usize,
    /// First row of the PAPER TRAIL, one blank row after `+ step`.
    pub trail_start: usize,
    pub total_rows: usize,
    pub max_scroll: usize,
}

pub fn page_content_layout(
    note_rows: usize,
    steps: usize,
    trail_rows: usize,
    viewport_rows: u16,
) -> PageContentLayout {
    let note_rows = note_rows.max(1);
    let viewport = viewport_rows as usize;
    // Two blank rows after notes keep the steps visually separated from the note,
    // regardless of viewport size. A trailing blank similarly separates the final
    // content section from the fixed footer when it scrolls into view.
    let steps_start = if steps == 0 {
        note_rows
    } else {
        note_rows.saturating_add(2)
    };
    let trail_start = steps_start + usize::from(steps > 0) + steps + 1;
    let total_rows = if trail_rows == 0 {
        trail_start
    } else {
        trail_start + trail_rows + 1
    };
    PageContentLayout {
        steps_start,
        trail_start,
        total_rows,
        max_scroll: total_rows.saturating_sub(viewport),
    }
}

/// The fixed frame around the task page's shared content viewport, which owns the
/// notes/steps allocation and scrolls as one region. The footer uses the same wrap engine
/// and width as its painter.
pub fn task_page_layout_with_meta(
    geo: &TierGeometry,
    title_rows: u16,
    meta: &str,
) -> TaskPageLayout {
    task_page_layout_rows(geo, title_rows, footer_rows(meta, geo.row_width).len())
}

fn footer_rows(meta: &str, width: u16) -> Vec<crate::ui::edit::WrappedRow> {
    crate::ui::edit::wrap_text(meta, usize::from(width.saturating_sub(2)))
}

fn task_page_layout_rows(
    geo: &TierGeometry,
    title_rows: u16,
    footer_rows: usize,
) -> TaskPageLayout {
    let bottom = [geo.rule_row, geo.status_row, geo.verb_row]
        .into_iter()
        .flatten()
        .min()
        .unwrap_or(geo.height);
    // Blank row 0, the title's wrapped rows from 1, divider, notes, steps, meta last.
    let title_rows = title_rows.max(1);
    let title_y: u16 = if bottom >= 2 { 1 } else { 0 };
    let title_end = title_y.saturating_add(title_rows);
    // Even at tiny heights the footer cannot overlap the title or the last note row.
    let footer_rows = u16::try_from(footer_rows)
        .unwrap_or(u16::MAX)
        .min(bottom.saturating_sub(title_end.saturating_add(1)));
    let meta_y = (bottom >= 4 && footer_rows > 0).then(|| bottom - footer_rows);
    let content_end = meta_y.unwrap_or(bottom);
    // The divider shows only when a note row survives under it; otherwise the
    // notes body starts directly under the title.
    let divider_y = if content_end >= title_end.saturating_add(2) {
        Some(title_end)
    } else {
        None
    };
    let notes_y = if bottom > title_end {
        divider_y.map(|y| y + 1).unwrap_or(title_end)
    } else {
        bottom
    };
    let content_rows = content_end.saturating_sub(notes_y);
    TaskPageLayout {
        bottom,
        title_y,
        divider_y,
        notes_y,
        notes_rows: content_rows,
        meta_y,
    }
}

/// Layout for the task page painted as a wide column: the header rule owns the selector row,
/// the body starts on the row after it, and the meta footer keeps the last row above the
/// shared footer. There is no in-page title block and no divider.
pub fn task_column_layout(geo: &TierGeometry) -> TaskPageLayout {
    task_column_layout_rows(geo, 1)
}

pub fn task_column_layout_with_meta(geo: &TierGeometry, meta: &str) -> TaskPageLayout {
    task_column_layout_rows(geo, footer_rows(meta, geo.row_width).len())
}

fn task_column_layout_rows(geo: &TierGeometry, footer_rows: usize) -> TaskPageLayout {
    let bottom = [geo.rule_row, geo.status_row, geo.verb_row]
        .into_iter()
        .flatten()
        .min()
        .unwrap_or(geo.height);
    let title_y = geo.selector_row.unwrap_or(0).min(bottom.saturating_sub(1));
    // The header is two rows: the title (glyph, identifier, state slot) on the selector
    // row and its dash rule directly under it. The body starts on the row below the rule.
    let notes_y = title_y.saturating_add(2).min(bottom);
    let footer_rows = u16::try_from(footer_rows)
        .unwrap_or(u16::MAX)
        .min(bottom.saturating_sub(notes_y.saturating_add(1)));
    let meta_y = (footer_rows > 0).then(|| bottom - footer_rows);
    let content_end = meta_y.unwrap_or(bottom);
    TaskPageLayout {
        bottom,
        title_y,
        divider_y: None,
        notes_y,
        notes_rows: content_end.saturating_sub(notes_y),
        meta_y,
    }
}

/// Borrowed inputs for [`paint_task_page`], avoiding a 33-argument call signature.
pub(super) struct TaskPagePaint<'a> {
    pub(super) header_rows: &'a [String],
    pub(super) header_identifier: Option<&'a str>,
    pub(super) header_identifier_task: Option<Uuid>,
    pub(super) title_cursor: Option<(u16, u16)>,
    pub(super) status_word: &'a str,
    pub(super) notes_rows: &'a [String],
    pub(super) notes_cursor: Option<(u16, u16)>,
    pub(super) more_lines: usize,
    pub(super) step_views: &'a [StepView],
    pub(super) stored_step_count: usize,
    pub(super) step_cursor: Option<usize>,
    pub(super) step_add_selected: bool,
    pub(super) step_scroll: usize,
    pub(super) step_marked: Option<usize>,
    pub(super) inline_step_editor: Option<&'a InlineStepEditor<'a>>,
    pub(super) block_rows: &'a [BlockPageRow],
    pub(super) block_cursor: Option<(usize, u16)>,
    pub(super) trail_rows: &'a [BlockPageRow],
    pub(super) meta: &'a str,
    pub(super) meta_assignee_x: Option<u16>,
    pub(super) meta_assignee_width: u16,
    pub(super) meta_base_x: Option<u16>,
    pub(super) meta_base_width: u16,
    pub(super) meta_scope_x: u16,
    pub(super) meta_scope_width: u16,
    pub(super) thread_slot_width: Option<u16>,
    pub(super) focus: Option<CaptureField>,
    pub(super) footer_input_open: bool,
    pub(super) column: bool,
}

/// The task page: full-height takeover hiding the selector row, header + notes + meta
/// footer. Field clicks reuse the shared-form hit targets, so one mouse map serves the
/// page and the form alike. `column` paints the wide-column body only: the header rule on
/// the selector row belongs to [`draw_task_column`].
pub(super) fn paint_task_page(
    frame: &mut Frame<'_>,
    geo: &TierGeometry,
    surface: Rect,
    page: TaskPagePaint<'_>,
    hits: &mut QueueHitMap,
) -> Option<TaskPageLayout> {
    let TaskPagePaint {
        header_rows,
        header_identifier,
        header_identifier_task,
        title_cursor,
        status_word,
        notes_rows,
        notes_cursor,
        more_lines,
        step_views,
        stored_step_count,
        step_cursor,
        step_add_selected,
        step_scroll,
        step_marked,
        inline_step_editor,
        block_rows,
        block_cursor,
        trail_rows,
        meta,
        meta_assignee_x,
        meta_assignee_width,
        meta_base_x,
        meta_base_width,
        meta_scope_x,
        meta_scope_width,
        thread_slot_width,
        focus,
        footer_input_open,
        column,
    } = page;
    let width = geo.row_width;
    if width == 0 || geo.height == 0 {
        return None;
    }
    let title_row_count = header_rows.len().max(1) as u16;
    let lay = if column {
        task_column_layout_with_meta(geo, meta)
    } else {
        task_page_layout_with_meta(geo, title_row_count, meta)
    };
    if lay.bottom == 0 {
        return None;
    }
    if !column {
        clear_area(
            frame.buffer_mut(),
            local_rect(surface, Rect::new(0, 0, width, lay.bottom)),
        );
    }

    // Header: every wrapped title row paints bold under a shared left gutter;
    // row 0 carries the status glyph and frames the dim right-aligned status
    // word, later rows indent into the glyph column. The scrollbar belongs only
    // to the content viewport below.
    let header_width = width.saturating_sub(2);
    let word = display_width(status_word);
    // The broad title region sits beneath the identifier hit so a view-mode header can
    // reserve the prefix for copy without making the rest of the title interactive.
    if !column {
        hits.push(
            QueueHitTarget::FormTitle,
            Rect::new(0, lay.title_y, width, title_row_count),
        );
    }
    if !column {
        for (offset, row_text) in header_rows.iter().enumerate() {
            let y = lay.title_y.saturating_add(offset as u16);
            // The builder caps `header_rows` to the page body; this clamp holds even
            // if a future caller forgets, because painting past `bottom` would
            // overwrite the rule/status/verb chrome the page must keep.
            if y >= lay.bottom {
                break;
            }
            let line = if offset == 0 {
                let (glyph, title) = row_text.split_once(' ').unwrap_or((row_text, ""));
                let prefix = format!("  {glyph} ");
                let identifier = header_identifier.unwrap_or_default();
                let identifier_gap = if identifier.is_empty() { "" } else { " " };
                let used = display_width(&prefix)
                    .saturating_add(display_width(identifier))
                    .saturating_add(display_width(identifier_gap))
                    .saturating_add(display_width(title));
                let mut spans = vec![Span::styled(prefix, style_bold())];
                if !identifier.is_empty() {
                    spans.push(Span::styled(identifier.to_string(), style_dim()));
                    spans.push(Span::styled(identifier_gap.to_string(), style_bold()));
                    if let Some(task) = header_identifier_task {
                        hits.push(
                            QueueHitTarget::TaskNumber(task),
                            Rect::new(
                                4,
                                y,
                                u16::try_from(display_width(identifier)).unwrap_or(u16::MAX),
                                1,
                            ),
                        );
                    }
                }
                spans.push(Span::styled(title.to_string(), style_bold()));
                if used + word < header_width as usize {
                    spans.push(Span::raw(" ".repeat(header_width as usize - used - word)));
                    spans.push(Span::styled(status_word.to_string(), style_dim()));
                }
                let title_cells = used.saturating_sub(4);
                if title_cells > 0 {
                    hits.push_copyable(Rect::new(
                        4,
                        y,
                        u16::try_from(title_cells).unwrap_or(u16::MAX),
                        1,
                    ));
                }
                Line::from(spans)
            } else {
                let has_identifier =
                    header_identifier.is_some_and(|identifier| !identifier.is_empty());
                let title_indent = 4usize
                    .saturating_add(header_identifier.map(display_width).unwrap_or(0))
                    .saturating_add(usize::from(has_identifier));
                let painted = format!("{}{row_text}", " ".repeat(title_indent));
                let title_cells = display_width(&painted).saturating_sub(title_indent);
                if title_cells > 0 {
                    hits.push_copyable(Rect::new(
                        u16::try_from(title_indent).unwrap_or(u16::MAX),
                        y,
                        u16::try_from(title_cells).unwrap_or(u16::MAX),
                        1,
                    ));
                }
                Line::from(Span::styled(painted, style_bold()))
            };
            put_line(frame, surface, y, header_width, &line);
        }
    }
    if !column {
        if let Some((cursor_row, cursor_col)) = title_cursor {
            // Every title row shares the four-cell gutter (two leading blanks plus
            // glyph and space), so the wrapped field starts at column 4 on all of them.
            let field_x = 4u16.min(width.saturating_sub(1));
            place_edit_cursor_at(
                frame,
                local_rect(
                    surface,
                    Rect::new(
                        field_x,
                        lay.title_y,
                        width.saturating_sub(field_x),
                        title_row_count,
                    ),
                ),
                cursor_row.min(title_row_count.saturating_sub(1)),
                cursor_col.min(width.saturating_sub(field_x).saturating_sub(1)),
            );
        }
    }

    // Divider, its right end naming wrapped note rows the window does not show.
    if let Some(y) = lay.divider_y {
        let tail = if more_lines > 0 {
            format!(" {more_lines} more ↓ ")
        } else {
            String::new()
        };
        let tail_w = display_width(&tail);
        let divider_width = width.saturating_sub(2);
        let dash_count = (divider_width as usize)
            .saturating_sub(2)
            .saturating_sub(tail_w);
        let dashes = "─".repeat(dash_count);
        put_line(
            frame,
            surface,
            y,
            divider_width,
            &Line::from(vec![
                Span::styled(format!("  {dashes}"), style_dim()),
                Span::styled(tail, style_dim()),
            ]),
        );
    }

    // Notes and steps form one vertical stream. Steps begin two blank rows after the
    // notes, and the header and metadata footer never participate in this scroll.
    // A blocked task's BLOCKED section and its rule lead the stream, ahead of the notes.
    let block_count = block_rows.len();
    let note_count = notes_rows.len().max(1);
    let step_rows: usize = step_views.iter().map(|step| step.rows.len().max(1)).sum();
    // Every checklist has a trailing add control, including an empty one.
    let content = page_content_layout(
        block_count + note_count,
        step_rows + 1,
        trail_rows.len(),
        lay.notes_rows,
    );
    let scroll = step_scroll.min(content.max_scroll);
    // Content has a two-cell gutter on both sides. An overflowing page keeps its
    // scrollbar outside that right gutter at the frame edge.
    let content_width = width.saturating_sub(if content.max_scroll > 0 { 3 } else { 2 });
    let notes_style = if focus == Some(CaptureField::Notes) {
        style_bold()
    } else {
        style_plain()
    };
    let done = step_views
        .iter()
        .filter(|step| !step.inserted)
        .take(stored_step_count)
        .filter(|step| step.done)
        .count();
    let inline_editor_first_row = inline_step_editor.map(|editor| {
        content.steps_start.saturating_add(1).saturating_add(
            step_views
                .iter()
                .take(editor.index)
                .map(|step| step.rows.len().max(1))
                .sum::<usize>(),
        )
    });
    // Whether a fenced code block is open before the next notes row, carried row to row so
    // only the first visible notes row counts the fences above it.
    let mut fence_carry: Option<(usize, bool)> = None;
    hits.scrolled = Some(ScrolledRows {
        area: Rect::new(0, lay.notes_y, width, lay.notes_rows),
        first: scroll,
    });
    for visible in 0..lay.notes_rows as usize {
        let absolute = scroll + visible;
        if absolute >= content.total_rows {
            break;
        }
        let y = lay.notes_y.saturating_add(visible as u16);
        let section = if absolute >= content.trail_start {
            trail_rows.get(absolute - content.trail_start)
        } else if absolute < block_count {
            block_rows.get(absolute)
        } else {
            None
        };
        if absolute >= content.trail_start || absolute < block_count {
            let Some(row) = section else {
                continue;
            };
            put_line(
                frame,
                surface,
                y,
                content_width,
                &paint_section_row(row, content_width),
            );
            if let Some(target) = row.target {
                hits.push(target, Rect::new(0, y, content_width, 1));
            }
            if !matches!(row.kind, BlockRowKind::Rule) {
                hits.push_copyable(Rect::new(2, y, content_width.saturating_sub(3), 1));
            }
        } else if absolute < block_count + note_count {
            let absolute = absolute - block_count;
            let text = notes_rows
                .get(absolute)
                .map(String::as_str)
                .unwrap_or("no notes yet");
            let style = if notes_rows.is_empty() {
                style_dim()
            } else {
                notes_style
            };
            let painted = if notes_rows.is_empty() || focus == Some(CaptureField::Notes) {
                paint_bounded_line(&format!("  {text} "), content_width, style)
            } else {
                let before = match fence_carry {
                    // The reference paint counts every row's fences afresh.
                    Some((next, open)) if next == absolute && !full_list_build() => open,
                    _ => {
                        notes_rows
                            .iter()
                            .take(absolute)
                            .filter(|row| crate::ui::markdown::is_fence_line(row))
                            .count()
                            % 2
                            == 1
                    }
                };
                fence_carry = Some((
                    absolute + 1,
                    before != crate::ui::markdown::is_fence_line(text),
                ));
                let mut in_fence = before;
                crate::ui::markdown::paint_notes_line(
                    &format!("  {text} "),
                    content_width as usize,
                    style,
                    &mut in_fence,
                )
            };
            put_line(frame, surface, y, content_width, &painted);
            hits.push(
                QueueHitTarget::FormNotes(absolute),
                Rect::new(0, y, content_width, 1),
            );
            // Notes body past the two-cell gutter (and the trailing pad space).
            hits.push_copyable(Rect::new(2, y, content_width.saturating_sub(3), 1));
        } else if absolute == content.steps_start {
            put_line(
                frame,
                surface,
                y,
                content_width,
                &paint_bounded_line(
                    &format!("  steps {done}/{stored_step_count}"),
                    content_width,
                    style_dim(),
                ),
            );
        } else if absolute > content.steps_start {
            let mut row = absolute - content.steps_start - 1;
            let mut found = None;
            for (index, step) in step_views.iter().enumerate() {
                let rows = step.rows.len().max(1);
                if row < rows {
                    found = Some((index, step, row));
                    break;
                }
                row -= rows;
            }
            if let Some((index, step, row_in_step)) = found {
                // Cursor, mark, and hit indices address stored steps, so a positioned add
                // draft painted between them takes no index of its own.
                let stored = (!step.inserted).then(|| {
                    index
                        - step_views
                            .iter()
                            .take(index)
                            .filter(|step| step.inserted)
                            .count()
                });
                let first_row = row_in_step == 0;
                let gutter = if first_row && stored.is_some() && stored == step_cursor {
                    "▸ "
                } else {
                    "  "
                };
                let glyph = if stored.is_some() && stored == step_marked {
                    "✗"
                } else if step.done {
                    "✓"
                } else {
                    "▪"
                };
                let text = step
                    .rows
                    .get(row_in_step)
                    .map(String::as_str)
                    .unwrap_or_default();
                let prefix = if first_row {
                    format!("{gutter}{glyph} ")
                } else {
                    "    ".to_string()
                };
                let editing = inline_step_editor.is_some_and(|editor| editor.index == index);
                let shown_text = if editing && text.trim().is_empty() && first_row {
                    inline_step_editor
                        .and_then(|editor| editor.refusal)
                        .map(|refusal| format!("step… · {refusal}"))
                        .unwrap_or_else(|| "step…".to_string())
                } else {
                    text.to_string()
                };
                put_line(
                    frame,
                    surface,
                    y,
                    content_width,
                    &paint_bounded_line(
                        &format!("{prefix}{shown_text} "),
                        content_width,
                        if editing { style_bold() } else { style_plain() },
                    ),
                );
                if let Some(stored) = stored {
                    hits.push(
                        QueueHitTarget::Step(stored),
                        Rect::new(0, y, content_width, 1),
                    );
                }
                // Every wrapped row belongs to the same step. The continuation aligns with
                // the first row's text and remains copyable without its selection gutter.
                let step_prefix = 4u16;
                hits.push_copyable(Rect::new(
                    step_prefix,
                    y,
                    content_width.saturating_sub(step_prefix).saturating_sub(1),
                    1,
                ));
            } else if row == 0 {
                put_line(
                    frame,
                    surface,
                    y,
                    content_width,
                    &paint_bounded_line(
                        if step_add_selected {
                            "▸ + step"
                        } else {
                            "   + step"
                        },
                        content_width,
                        if step_add_selected {
                            style_plain()
                        } else {
                            style_dim()
                        },
                    ),
                );
                hits.push(QueueHitTarget::StepAdd, Rect::new(0, y, content_width, 1));
            }
        }
    }
    if let (Some(editor), Some(first_row)) = (inline_step_editor, inline_editor_first_row) {
        let cursor_row = first_row.saturating_add(editor.cursor_row as usize);
        if cursor_row >= scroll && cursor_row < scroll.saturating_add(lay.notes_rows as usize) {
            place_edit_cursor_at(
                frame,
                local_rect(
                    surface,
                    Rect::new(
                        4,
                        lay.notes_y,
                        content_width.saturating_sub(5),
                        lay.notes_rows,
                    ),
                ),
                u16::try_from(cursor_row.saturating_sub(scroll)).unwrap_or(u16::MAX),
                editor.cursor_col.min(content_width.saturating_sub(5)),
            );
        }
    }
    if let Some((row, col)) = block_cursor {
        if row >= scroll && row < scroll.saturating_add(lay.notes_rows as usize) {
            place_edit_cursor_at(
                frame,
                local_rect(
                    surface,
                    Rect::new(0, lay.notes_y, content_width, lay.notes_rows),
                ),
                u16::try_from(row - scroll).unwrap_or(u16::MAX),
                col.min(content_width.saturating_sub(1)),
            );
        }
    }
    if let Some((row, col)) = notes_cursor {
        place_edit_cursor_at(
            frame,
            local_rect(
                surface,
                Rect::new(
                    2,
                    lay.notes_y,
                    content_width.saturating_sub(3),
                    lay.notes_rows,
                ),
            ),
            row.saturating_sub(u16::try_from(scroll).unwrap_or(u16::MAX))
                .min(lay.notes_rows.saturating_sub(1)),
            col.min(content_width.saturating_sub(2)),
        );
    }
    if content.max_scroll > 0 {
        paint_page_scrollbar(
            frame,
            surface,
            hits,
            &lay,
            width,
            scroll,
            content.total_rows,
        );
    }

    // Every footer row shares the inset. Field offsets are unwrapped display-cell
    // ranges, intersected with each wrapped row for both selection and pointer hits.
    if let Some(y) = lay.meta_y {
        let rows = footer_rows(meta, width);
        for (offset, row) in rows.iter().take(usize::from(lay.bottom - y)).enumerate() {
            put_line(
                frame,
                surface,
                y + offset as u16,
                width,
                &Line::from(Span::styled(format!("  {}", row.text), style_dim())),
            );
        }

        let mut component_x = 0u16;
        let mut env_slot = None;
        let mut thread_slot = None;
        let mut after_slot = None;
        let mut due_slot = None;
        let mut checkout_slot = None;
        let mut before_slots: Vec<(u64, u16, u16)> = Vec::new();
        for component in meta.split(" · ") {
            if component_x >= meta_scope_x {
                break;
            }
            let component_width = u16::try_from(display_width(component)).unwrap_or(u16::MAX);
            if let Some(list) = component.strip_prefix("before ") {
                let mut x = component_x.saturating_add(7);
                for item in list.split(", ") {
                    let cells = u16::try_from(display_width(item)).unwrap_or(u16::MAX);
                    if let Some(number) = item.strip_prefix('T').and_then(|n| n.parse().ok()) {
                        before_slots.push((number, x, cells));
                    }
                    x = x.saturating_add(cells).saturating_add(2);
                }
            }
            if component.starts_with(crate::ui::board::RUNS_ON) {
                env_slot = Some((component_x, component_width));
            }
            if component == "thread" || component.starts_with('#') {
                thread_slot = Some((component_x, component_width));
            }
            if component == "after" || component.starts_with("after T") {
                after_slot = Some((component_x, component_width));
            }
            if component == "checkout" || component.starts_with("checkout ") {
                checkout_slot = Some((component_x, component_width));
            }
            if component == "due" || component.starts_with("due ") {
                due_slot = Some((component_x, component_width));
            }
            component_x = component_x
                .saturating_add(component_width)
                .saturating_add(3);
        }
        // A meta line with no thread component (hand-built fixtures) uses the aggregate width.
        if thread_slot.is_none() {
            thread_slot = thread_slot_width.map(|slot_width| (0, slot_width));
        }
        let slots = [
            (
                CaptureField::Assignee,
                QueueHitTarget::FormAssignee,
                meta_assignee_x.map(|x| (x, meta_assignee_width)),
            ),
            (CaptureField::Env, QueueHitTarget::FormEnv, env_slot),
            (
                CaptureField::Base,
                QueueHitTarget::FormBase,
                meta_base_x.map(|x| (x, meta_base_width)),
            ),
            (
                CaptureField::Checkout,
                QueueHitTarget::FormCheckout,
                checkout_slot,
            ),
            (CaptureField::Due, QueueHitTarget::FormDue, due_slot),
            (CaptureField::After, QueueHitTarget::FormAfter, after_slot),
            (
                CaptureField::Thread,
                QueueHitTarget::FormThread,
                thread_slot,
            ),
            (
                CaptureField::Scope,
                QueueHitTarget::FormScope,
                Some((meta_scope_x, meta_scope_width)),
            ),
        ];
        for (field, target, slot) in slots {
            let Some((start, cells)) = slot else { continue };
            for area in footer_field_rects(meta, &rows, &lay, start, cells, width) {
                if focus == Some(field) {
                    let buffer = frame.buffer_mut();
                    for x in area.x..area.right() {
                        buffer[(
                            surface.x.saturating_add(x),
                            surface.y.saturating_add(area.y),
                        )]
                            .set_style(
                                Style::default()
                                    .add_modifier(Modifier::REVERSED)
                                    .remove_modifier(Modifier::DIM),
                            );
                    }
                }
                if !footer_input_open {
                    hits.push(target, area);
                }
            }
        }
        if !footer_input_open {
            for (number, start, cells) in before_slots {
                for area in footer_field_rects(meta, &rows, &lay, start, cells, width) {
                    hits.push(QueueHitTarget::FooterBefore(number), area);
                }
            }
        }
    }
    Some(lay)
}

/// One row of a task-page section (BLOCKED, REVIEW, PAPER TRAIL): the `▸` gutter on a selected
/// stop, the closing rule, or text in the row's weight.
fn paint_section_row(row: &BlockPageRow, content_width: u16) -> Line<'static> {
    let gutter = if row.selected { "▸ " } else { "  " };
    let room = (content_width as usize).saturating_sub(2);
    match row.kind {
        BlockRowKind::Rule => paint_bounded_line(
            &format!("  {}", "─".repeat(room)),
            content_width,
            style_plain(),
        ),
        kind => paint_bounded_line(
            &format!("{gutter}{}", row.text),
            content_width,
            match kind {
                BlockRowKind::Dim => style_dim(),
                BlockRowKind::Bold => style_bold(),
                _ => style_plain(),
            },
        ),
    }
}

/// Project an unwrapped display-cell range through the shared wrap engine's rows.
/// Raw scalar offsets locate row starts, while display widths preserve wide glyphs.
fn footer_field_rects(
    meta: &str,
    rows: &[crate::ui::edit::WrappedRow],
    lay: &TaskPageLayout,
    start: u16,
    cells: u16,
    width: u16,
) -> Vec<Rect> {
    let Some(y) = lay.meta_y else {
        return Vec::new();
    };
    let mut offsets = vec![0usize];
    for ch in meta.chars() {
        offsets.push(offsets.last().copied().unwrap_or(0) + display_width(&ch.to_string()));
    }
    let start = usize::from(start);
    let end = start.saturating_add(usize::from(cells));
    rows.iter()
        .take(usize::from(lay.bottom - y))
        .enumerate()
        .filter_map(|(index, row)| {
            let row_start = offsets[row.first_raw];
            let left = start.max(row_start);
            let right = end
                .min(row_start.saturating_add(row.width.min(usize::from(width.saturating_sub(2)))));
            (right > left).then(|| {
                Rect::new(
                    2 + (left - row_start) as u16,
                    y + index as u16,
                    (right - left) as u16,
                    1,
                )
            })
        })
        .collect()
}

/// Paint the shared-content scroll indicator on the viewport's right edge. The
/// thumb reports the visible fraction and moves with the same row offset used to
/// render notes and steps.
fn paint_page_scrollbar(
    frame: &mut Frame<'_>,
    surface: Rect,
    hits: &mut QueueHitMap,
    lay: &TaskPageLayout,
    width: u16,
    scroll: usize,
    total_rows: usize,
) {
    let viewport = lay.notes_rows;
    if width == 0 || viewport == 0 || !scrollbar::needs_scrollbar(total_rows, viewport as usize) {
        return;
    }
    let track = Rect::new(width - 1, lay.notes_y, 1, viewport);
    scrollbar::paint(frame, local_rect(surface, track), scroll, total_rows);
    let zone = scrollbar::grab_zone(track);
    for row in 0..track.height {
        let jump = scrollbar::click_to_offset(row, track.height, total_rows, viewport as usize);
        hits.push(
            QueueHitTarget::PageScroll(jump),
            Rect::new(zone.x, track.y.saturating_add(row), zone.width, 1),
        );
    }
}

/// A page footer chooser stacks its options directly above the field being answered.
pub(super) fn paint_page_form_dropdown(
    frame: &mut Frame<'_>,
    geo: &TierGeometry,
    surface: Rect,
    dropdown: FormDropdown<'_>,
    lay: &TaskPageLayout,
    meta: &str,
    hits: &mut QueueHitMap,
) {
    let width = geo.row_width;
    if width == 0 || dropdown.options.is_empty() {
        return;
    }
    // The dropdown anchors on the meta footer, which never moves with the steps,
    // and never opens while a field edit owns the page.
    let Some(meta_y) = lay.meta_y else {
        return;
    };
    let anchor = footer_field_rects(
        meta,
        &footer_rows(meta, width),
        lay,
        dropdown.anchor_x.saturating_sub(2),
        1,
        width,
    )
    .into_iter()
    .next();
    let anchor_y = anchor.map_or(meta_y, |area| area.y);
    let anchor_x = anchor.map_or(2, |area| area.x);
    let max_label = dropdown
        .options
        .iter()
        .map(|option| display_width(option))
        .max()
        .unwrap_or(0);
    let col_w = (max_label + 4).min(width as usize).max(8);
    let rows_fit = anchor_y.saturating_sub(1) as usize;
    let rows = rows_fit.min(dropdown.options.len());
    if rows == 0 {
        return;
    }
    let selected = dropdown
        .selected
        .min(dropdown.options.len().saturating_sub(1));
    // Keep the selection visible: window the options like the corner dropdown does.
    let scroll = if selected < rows {
        0
    } else {
        (selected + 1 - rows).min(dropdown.options.len() - rows)
    };
    // Options read top to bottom in list order, the last visible one directly above
    // the footer, so `Down` (the next option) moves the marker down the screen.
    let top = anchor_y - rows as u16;
    for (j, opt) in dropdown.options.iter().enumerate().skip(scroll).take(rows) {
        let y = top + (j - scroll) as u16;
        let marker = if j == selected { "▸ " } else { "  " };
        let body = present_line(&format!("{marker}{opt}"), col_w);
        let text = if display_width(&body) >= col_w {
            body
        } else {
            format!("{}{}", body, " ".repeat(col_w - display_width(&body)))
        };
        let x = anchor_x.min(width);
        let painted_width = u16::try_from(col_w)
            .unwrap_or(u16::MAX)
            .min(width.saturating_sub(x));
        put_line_at(
            frame,
            surface,
            Rect::new(x, y, painted_width, 1),
            &paint_bounded_line(&text, painted_width, style_plain()),
        );
        let area = Rect::new(x, y, painted_width, 1);
        hits.push(QueueHitTarget::FormDropdownOption(j), area);
        hits.push_copyable(area);
    }
}
