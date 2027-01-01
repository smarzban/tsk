//! Board overlay dispatch, inline title/notes editors, and form verb bars.

mod cards;
mod modal;
mod pickers;

use ratatui_core::layout::Rect;
use ratatui_core::terminal::Frame;

use crate::ui::capture::CaptureField;
use crate::ui::edit::{place_edit_cursor, place_edit_cursor_at};
use crate::ui::present_line;
use crate::ui::tier::{Tier, TierGeometry};

pub(super) use self::cards::wrapped_rows;
pub use self::cards::{CleanupCardLine, CleanupLayout, CleanupTitle};
pub use self::pickers::AfterPickerPaint;

use self::cards::{paint_block_card, paint_cleanup_card, CleanupCard, PROJECT_TITLE_EDIT_FOOTER};
pub(super) use self::modal::paint_palette_query;
#[cfg(test)]
pub(super) use self::modal::{modal_legend_line, PALETTE_FOOTER};
use self::modal::{paint_help_overlay, paint_palette_overlay, ASSIGNEE_PERSON_FOOTER};
use self::pickers::{paint_after_picker, paint_scope_dropdown, ScopeDropdownPaint};
use super::chrome::bottom_input_slot;
use super::primitives::{clear_area, paint_bounded_line, put_line};
use super::task_page::{paint_page_form_dropdown, paint_task_page, TaskPagePaint};
use super::types::{local_rect, QueueHitMap, QueueOverlay, VerbEntry};
use super::{editor_field_width, editor_row_budget, style_bold};

/// The quick-add line's verbs, and those of the list of names while it is open.
pub(crate) fn quick_add_verbs(completing: bool) -> &'static [VerbEntry<'static>] {
    if completing {
        COMPLETION_VERBS
    } else {
        QUICK_ADD_VERBS
    }
}

const COMPLETION_VERBS: &[VerbEntry<'static>] = &[
    VerbEntry {
        key: "tab",
        label: "complete",
        shed: 0,
    },
    VerbEntry {
        key: "↑↓",
        label: "move",
        shed: 1,
    },
    VerbEntry {
        key: "enter",
        label: "add",
        shed: 0,
    },
    VerbEntry {
        key: "esc",
        label: "close list",
        shed: 0,
    },
];

const QUICK_ADD_VERBS: &[VerbEntry<'static>] = &[
    VerbEntry {
        key: "enter",
        label: "add",
        shed: 0,
    },
    VerbEntry {
        key: "tab",
        label: "notes",
        shed: 1,
    },
    VerbEntry {
        key: "esc",
        label: "close",
        shed: 0,
    },
];

/// Shared-form verb rows. The renderer and mouse mapper both read these exact arrays, so a
/// painted Save or Cancel control cannot promise a key route different from the one it sends.
const FORM_TITLE_VERBS: &[VerbEntry<'static>] = &[
    VerbEntry {
        key: "enter",
        label: "next",
        shed: 1,
    },
    VerbEntry {
        key: "shift+enter",
        label: "save",
        shed: 0,
    },
    VerbEntry {
        key: "esc",
        label: "cancel",
        shed: 0,
    },
];
/// Notes names its plain Enter too: it opens a line rather than saving (#204). It goes last so
/// a narrow pane clips the hint before the save and cancel routes.
const FORM_NOTES_VERBS: &[VerbEntry<'static>] = &[
    VerbEntry {
        key: "shift+enter",
        label: "save",
        shed: 0,
    },
    VerbEntry {
        key: "tab",
        label: "next",
        shed: 2,
    },
    VerbEntry {
        key: "esc",
        label: "cancel",
        shed: 0,
    },
    VerbEntry {
        key: "enter",
        label: "new line",
        shed: 1,
    },
];
const FORM_THREAD_VERBS: &[VerbEntry<'static>] = &[
    VerbEntry {
        key: "shift+enter",
        label: "save",
        shed: 0,
    },
    VerbEntry {
        key: "tab",
        label: "next",
        shed: 1,
    },
    VerbEntry {
        key: "esc",
        label: "cancel",
        shed: 0,
    },
];
const FORM_SCOPE_VERBS: &[VerbEntry<'static>] = &[
    VerbEntry {
        key: "enter",
        label: "choose",
        shed: 0,
    },
    VerbEntry {
        key: "space",
        label: "cycle",
        shed: 1,
    },
    VerbEntry {
        key: "esc",
        label: "cancel",
        shed: 0,
    },
];
const FORM_ASSIGNEE_VERBS: &[VerbEntry<'static>] = &[
    VerbEntry {
        key: "space/←→",
        label: "cycle",
        shed: 1,
    },
    VerbEntry {
        key: "enter",
        label: "choose",
        shed: 0,
    },
    VerbEntry {
        key: "esc",
        label: "cancel",
        shed: 0,
    },
];
const FORM_BASE_VERBS: &[VerbEntry<'static>] = &[
    VerbEntry {
        key: "enter",
        label: "choose",
        shed: 0,
    },
    VerbEntry {
        key: "esc",
        label: "cancel",
        shed: 0,
    },
];
const FORM_SCOPE_DROPDOWN_VERBS: &[VerbEntry<'static>] = &[
    VerbEntry {
        key: "↑↓",
        label: "move",
        shed: 1,
    },
    VerbEntry {
        key: "enter",
        label: "choose",
        shed: 0,
    },
    VerbEntry {
        key: "esc",
        label: "close",
        shed: 0,
    },
];

pub(crate) fn form_verb_items(
    focus: CaptureField,
    scope_dropdown_open: bool,
) -> &'static [VerbEntry<'static>] {
    if scope_dropdown_open {
        return FORM_SCOPE_DROPDOWN_VERBS;
    }
    match focus {
        CaptureField::Title => FORM_TITLE_VERBS,
        CaptureField::Notes => FORM_NOTES_VERBS,
        CaptureField::Thread | CaptureField::Due => FORM_THREAD_VERBS,
        CaptureField::Scope => FORM_SCOPE_VERBS,
        CaptureField::Assignee => FORM_ASSIGNEE_VERBS,
        CaptureField::Env | CaptureField::Base | CaptureField::Checkout | CaptureField::After => {
            FORM_BASE_VERBS
        }
    }
}

/// Verb bar for the Title editor: one field, so Tab has nothing to move focus
/// between and Shift+Enter saves.
pub(super) const EDIT_TITLE_VERBS: &[VerbEntry<'static>] = &[
    VerbEntry {
        key: "shift+enter",
        label: "save",
        shed: 0,
    },
    VerbEntry {
        key: "esc",
        label: "cancel",
        shed: 0,
    },
];

/// Verb bar for the Notes editor: plain Enter opens a line, so Shift+Enter saves. Tab stays
/// unbound.
pub(super) const EDIT_NOTES_VERBS: &[VerbEntry<'static>] = &[
    VerbEntry {
        key: "shift+enter",
        label: "save",
        shed: 0,
    },
    VerbEntry {
        key: "esc",
        label: "cancel",
        shed: 0,
    },
    VerbEntry {
        key: "enter",
        label: "new line",
        shed: 1,
    },
];

/// Paint palette / help / scope dropdown over the base frame.
///
/// Standard: floating overlay. Compact: full-viewport takeover when height is tight.
pub(super) fn paint_overlay(
    frame: &mut Frame<'_>,
    overlay: &QueueOverlay<'_>,
    geo: &TierGeometry,
    surface: Rect,
    hits: &mut QueueHitMap,
) {
    match overlay {
        QueueOverlay::None => {}
        QueueOverlay::Palette { query, commands } => {
            paint_palette_overlay(frame, geo, surface, query, commands, hits);
        }
        QueueOverlay::Help {
            query,
            lines,
            scroll,
        } => {
            paint_help_overlay(frame, geo, surface, query, lines, *scroll, hits);
        }
        QueueOverlay::BlockCard(card) => {
            paint_block_card(frame, geo, surface, card, hits);
        }
        QueueOverlay::CleanupConfirm {
            title,
            lines,
            scroll,
            follow,
        } => {
            paint_cleanup_card(
                frame,
                geo,
                surface,
                CleanupCard {
                    title,
                    lines,
                    scroll: *scroll,
                    follow: *follow,
                },
                hits,
            );
        }
        QueueOverlay::ScopeDropdown {
            options,
            selected,
            tabs,
            title,
            query,
            removable,
            editing,
        } => {
            let legend = if editing.is_some() {
                Some(PROJECT_TITLE_EDIT_FOOTER)
            } else {
                removable.then_some(ASSIGNEE_PERSON_FOOTER)
            };
            paint_scope_dropdown(
                frame,
                geo,
                surface,
                ScopeDropdownPaint {
                    options,
                    selected: *selected,
                    tabs: *tabs,
                    title_override: *title,
                    query: *query,
                    legend,
                    editing: *editing,
                },
                hits,
            );
        }
        QueueOverlay::AfterPicker(picker) => {
            paint_after_picker(frame, geo, surface, picker, hits);
        }
        QueueOverlay::EditTitle {
            ref draft,
            cursor_col,
        } => {
            paint_edit_title_overlay(frame, geo, surface, draft, *cursor_col);
        }
        QueueOverlay::EditNotes {
            ref rows,
            cursor_row,
            cursor_col,
        } => {
            paint_edit_notes_overlay(frame, geo, surface, rows, *cursor_row, *cursor_col);
        }
        QueueOverlay::QuickAdd { .. } | QueueOverlay::Search { .. } => {}
        QueueOverlay::TaskPage {
            ref header_rows,
            ref header_identifier,
            header_identifier_task,
            ref title_cursor,
            status_word,
            ref notes_rows,
            notes_cursor,
            more_lines,
            ref step_views,
            stored_step_count,
            step_cursor,
            step_add_selected,
            step_scroll,
            step_marked,
            ref inline_step_editor,
            ref block_rows,
            block_cursor,
            ref trail_rows,
            bottom_input: _,
            ref meta,
            meta_assignee_x,
            meta_assignee_width,
            meta_base_x,
            meta_base_width,
            meta_scope_x,
            meta_scope_width,
            thread_slot_width,
            focus,
            scope_dropdown,
        } => {
            let page_layout = paint_task_page(
                frame,
                geo,
                surface,
                TaskPagePaint {
                    header_rows,
                    header_identifier: header_identifier.as_deref(),
                    header_identifier_task: *header_identifier_task,
                    title_cursor: *title_cursor,
                    status_word,
                    notes_rows,
                    notes_cursor: *notes_cursor,
                    more_lines: *more_lines,
                    step_views,
                    stored_step_count: *stored_step_count,
                    step_cursor: *step_cursor,
                    step_add_selected: *step_add_selected,
                    step_scroll: *step_scroll,
                    step_marked: *step_marked,
                    inline_step_editor: inline_step_editor.as_ref(),
                    block_rows,
                    block_cursor: *block_cursor,
                    trail_rows,
                    meta,
                    meta_assignee_x: *meta_assignee_x,
                    meta_assignee_width: *meta_assignee_width,
                    meta_base_x: *meta_base_x,
                    meta_base_width: *meta_base_width,
                    meta_scope_x: *meta_scope_x,
                    meta_scope_width: *meta_scope_width,
                    thread_slot_width: *thread_slot_width,
                    focus: *focus,
                    footer_input_open: bottom_input_slot(overlay).is_some(),
                    column: false,
                },
                hits,
            );
            if let (Some(dropdown), Some(lay)) = (scope_dropdown, page_layout) {
                paint_page_form_dropdown(frame, geo, surface, *dropdown, &lay, meta, hits);
            }
        }
    }
}

fn clear_compact_takeover(frame: &mut Frame<'_>, geo: &TierGeometry, surface: Rect) {
    // `Clear` resets every cell in the region to a blank default cell. A `Paragraph::new("")`
    // does not: it only sets style over the area and writes no symbols, so it never erases
    // whatever the base list already painted underneath it. Compact is a full-viewport
    // takeover, so the whole viewport is cleared before the editor paints its own rows.
    if geo.tier == Tier::Compact && geo.viewport_height > 0 {
        let area = Rect::new(0, geo.viewport_top, geo.row_width, geo.viewport_height);
        clear_area(frame.buffer_mut(), local_rect(surface, area));
    }
}

fn paint_edit_title_overlay(
    frame: &mut Frame<'_>,
    geo: &TierGeometry,
    surface: Rect,
    draft: &str,
    cursor_col: u16,
) {
    let width = geo.row_width;
    let height = geo.height;
    if width == 0 || height == 0 {
        return;
    }
    clear_compact_takeover(frame, geo, surface);
    let y = geo.viewport_top;
    let label = "  title  ";
    let avail = editor_field_width(geo);
    // `draft` already carries the cursor-aware horizontal window computed by the board at
    // this exact width; `present_line` here is idempotent on a string already inside
    // `avail`, matching every other overlay's paint step.
    let shown = present_line(draft, avail);
    let text = format!("{}{}", label, shown);
    put_line(
        frame,
        surface,
        y,
        width,
        &paint_bounded_line(&text, width, style_bold()),
    );
    let region = Rect::new(
        (label.len() as u16).min(width.saturating_sub(1)),
        y,
        (avail as u16).min(width),
        1,
    );
    place_edit_cursor(
        frame,
        local_rect(surface, region),
        cursor_col.min(avail as u16),
    );
}

/// Paint full-width notes editor (standard or compact takeover).
fn paint_edit_notes_overlay(
    frame: &mut Frame<'_>,
    geo: &TierGeometry,
    surface: Rect,
    rows: &[String],
    cursor_row: u16,
    cursor_col: u16,
) {
    let width = geo.row_width;
    let height = geo.height;
    if width == 0 || height == 0 {
        return;
    }
    clear_compact_takeover(frame, geo, surface);
    let start_y = geo.viewport_top;
    // Bound by the takeover region, not just the frame height: an over-tall draft must not
    // paint into the rule or status rows below it.
    let limit_y = start_y.saturating_add(editor_row_budget(geo));
    let label = "  notes  ";
    let label_w = label.len() as u16;
    let avail = editor_field_width(geo);
    for (i, row) in rows.iter().enumerate() {
        let y = start_y.saturating_add(i as u16);
        if y >= height || y >= limit_y {
            break;
        }
        let pad = if i == 0 { "" } else { "         " };
        let body = present_line(row, avail);
        let text = if i == 0 {
            format!("{}{}", label, body)
        } else {
            format!("{}{}", pad, body)
        };
        put_line(
            frame,
            surface,
            y,
            width,
            &paint_bounded_line(&text, width, style_bold()),
        );
    }
    if !rows.is_empty() && start_y < limit_y {
        // The region spans every row actually painted above so `place_edit_cursor_at` can
        // clamp `cursor_row` inside it instead of the caret always landing on row 0 (N1).
        let painted_rows = (rows.len() as u16).min(height.saturating_sub(start_y));
        let painted_rows = painted_rows.min(limit_y.saturating_sub(start_y)).max(1);
        let region = Rect::new(
            label_w.min(width.saturating_sub(1)),
            start_y,
            (avail as u16).min(width),
            painted_rows,
        );
        place_edit_cursor_at(
            frame,
            local_rect(surface, region),
            cursor_row,
            cursor_col.min(avail as u16),
        );
    }
}
