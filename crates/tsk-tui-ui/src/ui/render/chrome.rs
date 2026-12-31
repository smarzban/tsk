//! Footer, bottom input slot, status line, idle context, and row metadata.

use ratatui_core::layout::Rect;
use ratatui_core::terminal::Frame;
use ratatui_core::text::{Line, Span};

use crate::domain::{Task, TaskScope};
use crate::ui::edit::place_edit_cursor;
use crate::ui::present_line;
use crate::ui::tier::TierGeometry;

use super::completion::paint_completion;
use super::frame::StatusHint;
use super::header_verbs::{paint_verb_bar, VERB_SEPARATOR};
use super::overlays::{
    form_verb_items, paint_palette_query, quick_add_verbs, wrapped_rows, EDIT_NOTES_VERBS,
    EDIT_TITLE_VERBS,
};
use super::primitives::{bound_line, paint_bounded_line, put_line};
use super::projects_index::paint_rule_row;
use super::types::{
    local_rect, BottomInputSlot, HomeFrame, QueueFrameModel, QueueHitMap, QueueHitTarget,
    QueueOverlay,
};
use super::{
    display_width, short_project, strip_color, style_bold, style_dim, style_plain,
    style_reverse_bold,
};

/// Rule, status and verb rows. `shared` marks the wide footer, which also owns the palette
/// query row its column can no longer paint.
#[allow(clippy::too_many_arguments)]
pub(super) fn paint_footer(
    frame: &mut Frame<'_>,
    model: &QueueFrameModel<'_>,
    geo: &TierGeometry,
    surface: Rect,
    hits: &mut QueueHitMap,
    hint: Option<StatusHint<'_>>,
    shared: bool,
    // Rows reserved above the status row for a wrapped idle context.
    context_extra: u16,
) {
    let width = geo.row_width;
    let footer_top = [geo.rule_row, geo.status_row, geo.verb_row]
        .into_iter()
        .flatten()
        .min()
        .unwrap_or(geo.height);
    if footer_top < geo.height {
        hits.footer = Some(Rect::new(
            0,
            footer_top,
            width,
            geo.height.saturating_sub(footer_top),
        ));
    }
    if let Some(row) = geo.rule_row {
        put_line(frame, surface, row, width, &paint_rule_row(width));
    }

    if let Some(row) = geo.status_row {
        if let Some(input) = bottom_input_slot(&model.overlay) {
            // Every slot has the same reserved row above the cursor line. A surface
            // can use it for a contextual refusal without replacing its input.
            if let Some(message_row) = row
                .checked_sub(1)
                .filter(|message_row| geo.rule_row.is_some_and(|rule_row| *message_row > rule_row))
            {
                if let Some(message) = input.message {
                    paint_bottom_input_message(frame, surface, message_row, width, message);
                } else {
                    // The reserved row carries the input's context while no refusal claims
                    // it: the selected project's path under a search, the destination of a
                    // quick-add draft. Keys stay on the verb row.
                    let context = match &model.overlay {
                        QueueOverlay::Search { .. } if model.projects_index => {
                            Some(index_selected_path(model))
                        }
                        QueueOverlay::QuickAdd {
                            destination,
                            recovery: false,
                            ..
                        } if input.above_rows.is_empty() => Some(format!(" add to {destination}")),
                        _ => None,
                    };
                    if let Some(context) = context {
                        put_line(
                            frame,
                            surface,
                            message_row,
                            width,
                            &paint_bounded_line(&context, width, style_dim()),
                        );
                    }
                }
            }
            paint_bottom_input_slot(frame, surface, row, width, input);
            match &model.overlay {
                QueueOverlay::QuickAdd {
                    destination,
                    recovery,
                    completion,
                    ..
                } => {
                    hits.push(QueueHitTarget::QuickAddInput, Rect::new(0, row, width, 1));
                    // When the quick-add draft wraps onto the reserved row above the input line,
                    // keep the destination row visible on the blank row below the input (leaving
                    // the rule row above untouched).
                    if !input.above_rows.is_empty() && !recovery {
                        if let Some(dest_y) = row
                            .checked_add(1)
                            .filter(|y| geo.verb_row.is_some_and(|verb| *y < verb))
                        {
                            let context = format!(" add to {destination}");
                            put_line(
                                frame,
                                surface,
                                dest_y,
                                width,
                                &paint_bounded_line(&context, width, style_dim()),
                            );
                        }
                    }
                    if let Some(list) = *completion {
                        let bottom = row.saturating_sub((input.above_rows.len() as u16).max(1));
                        paint_completion(frame, surface, bottom, width, list, hits);
                    }
                }
                QueueOverlay::Search { .. } => {
                    hits.push(QueueHitTarget::Search, Rect::new(0, row, width, 1));
                }
                _ => {}
            }
        } else {
            let mut idle = idle_context(model);
            // A wrapped idle context fills the rows reserved above the status line; its
            // last row keeps the status line's hint. A status message takes the status row
            // and leaves the reserved rows blank, so the list never changes height with it.
            if context_extra > 0 && model.status_message.is_none() {
                let mut rows = idle_context_rows(&idle, width);
                let reserved = context_extra as usize;
                // Rows sit bottom-aligned on the status row: a context shorter than the
                // reservation (another index row's longer path set it) leaves blanks above.
                let last = rows.pop().unwrap_or_default();
                let overflow = rows.len().saturating_sub(reserved);
                let rest: Vec<String> = rows.drain(rows.len() - overflow..).collect();
                let lead = reserved - rows.len();
                for (index, text) in rows.into_iter().enumerate() {
                    put_line(
                        frame,
                        surface,
                        row + (lead + index) as u16,
                        width,
                        &paint_bounded_line(&text, width, style_dim()),
                    );
                }
                // Only a frame too short to reserve every row joins the leftovers onto the
                // status line, which bounds them.
                idle = rest.concat() + &last;
            }
            let row = row + context_extra;
            let (line, undo_hit) = paint_status_line(
                model.status_message,
                model.status_undo_offset,
                model.status_undo_width,
                &idle,
                width,
                hint,
            );
            put_line(frame, surface, row, width, &line);
            if let Some((x, w)) = undo_hit {
                hits.push(QueueHitTarget::DeleteNoticeUndo, Rect::new(x, row, w, 1));
            }
            if shared {
                if let QueueOverlay::Palette { query, .. } = &model.overlay {
                    paint_palette_query(frame, surface, row, width, query, hits);
                }
            }
        }
    }

    if let Some(row) = geo.verb_row {
        let budget = geo.verb_bar_entry_budget as usize;
        let verb_items = match &model.overlay {
            // The modal card painted for each of these owns its own footer legend now;
            // the board's verb bar stays blank underneath it.
            QueueOverlay::Palette { .. }
            | QueueOverlay::Help { .. }
            | QueueOverlay::BlockCard(_)
            | QueueOverlay::CleanupConfirm { .. }
            | QueueOverlay::ScopeDropdown { .. }
            | QueueOverlay::AfterPicker(_) => &[],
            QueueOverlay::QuickAdd { recovery, .. } if *recovery => &[],
            QueueOverlay::QuickAdd { completion, .. } => quick_add_verbs(completion.is_some()),
            QueueOverlay::Search { .. } => model.verb_items,
            // The page's field edits keep the form legends; its view mode reads the
            // model-computed page verbs (status-dependent, like the board row's own).
            QueueOverlay::TaskPage {
                focus,
                scope_dropdown,
                ..
            } => match focus {
                Some(focus) => form_verb_items(*focus, scope_dropdown.is_some()),
                None => model.verb_items,
            },
            // Retained only for direct renderer fixtures. Live task edits use TaskForm.
            QueueOverlay::EditTitle { .. } => EDIT_TITLE_VERBS,
            QueueOverlay::EditNotes { .. } => EDIT_NOTES_VERBS,
            QueueOverlay::None => model.verb_items,
        };
        let prefix_verbs = matches!(
            model.overlay,
            QueueOverlay::None | QueueOverlay::TaskPage { focus: None, .. },
        );
        // Save recovery owns this row with its refusal. A wrapped quick-add draft also
        // takes the reserved row above the input for its own continuation, so its refusal
        // moves down here rather than vanishing.
        let quick_add_message = match &model.overlay {
            QueueOverlay::QuickAdd { recovery: true, .. } => model.status_message,
            QueueOverlay::QuickAdd { input, .. } if !input.above_rows.is_empty() => {
                input.refusal.or(model.status_message)
            }
            _ => None,
        };
        if matches!(
            &model.overlay,
            QueueOverlay::QuickAdd { recovery: true, .. }
        ) || quick_add_message.is_some()
        {
            if let Some(message) = quick_add_message {
                paint_bottom_input_message(frame, surface, row, width, message);
            }
            // The row is a notice while the message holds it: a click there is inert, it
            // must not read as an outside click that discards the draft.
            hits.push(QueueHitTarget::ModalChrome, Rect::new(0, row, width, 1));
        } else {
            let (line, verb_hits) = paint_verb_bar(verb_items, budget, width, prefix_verbs);
            put_line(frame, surface, row, width, &line);
            for (index, x, w) in verb_hits {
                let target = if verb_items.get(index).is_some_and(|entry| entry.key == "↑↓") {
                    QueueHitTarget::ModalChrome
                } else {
                    QueueHitTarget::Verb(index)
                };
                hits.push(target, Rect::new(x, row, w, 1));
            }
        }
    }
}

/// Reserve breathing room around a shared bottom input by taking two rows from the list.
///
/// At the 40×10 operating floor this leaves four list rows, so both blank rows remain. On
/// shorter frames with fewer than two viewport rows we retain the ordinary compact geometry:
/// functional chrome wins over decorative spacing.
pub(super) fn bottom_input_slot_geometry(
    geo: TierGeometry,
    overlay: &QueueOverlay<'_>,
) -> TierGeometry {
    bottom_input_geometry(geo, bottom_input_slot(overlay).is_some())
}

/// Return the frame geometry after reserving a shared bottom input slot. Payload
/// builders use this too, so their wrapped content has the same row budget as the
/// renderer that eventually paints it.
pub(crate) fn bottom_input_geometry(mut geo: TierGeometry, active: bool) -> TierGeometry {
    if !active || geo.viewport_height < 2 {
        return geo;
    }

    geo.viewport_height -= 2;
    geo.rule_row = geo.rule_row.map(|row| row.saturating_sub(2));
    geo.status_row = geo.status_row.map(|row| row.saturating_sub(1));
    geo
}

/// Extract the input supplied by either current user of the shared bottom slot.
/// Keeping this seam beside the geometry prevents a new capture surface from
/// accidentally reserving rows differently from the line it paints.
pub(super) fn bottom_input_slot<'a>(
    overlay: &'a QueueOverlay<'a>,
) -> Option<&'a BottomInputSlot<'a>> {
    match overlay {
        QueueOverlay::QuickAdd { input, .. } | QueueOverlay::Search { input } => Some(input),
        QueueOverlay::TaskPage { bottom_input, .. } => bottom_input.as_ref(),
        _ => None,
    }
}

/// An input's placeholder in `width` cells. Its ` · `-separated hints (quick-add's
/// `!p project · !t thread …`) leave whole from the right, never cut, as footer entries do.
pub(super) fn fit_placeholder(placeholder: &str, width: usize) -> String {
    let parts: Vec<&str> = placeholder.split(VERB_SEPARATOR).collect();
    (1..=parts.len())
        .rev()
        .map(|count| parts[..count].join(VERB_SEPARATOR))
        .find(|shown| display_width(shown) <= width)
        .unwrap_or_else(|| present_line(parts[0], width))
}

/// Paint a shared bottom input: a bold prompt glyph, mono body, dim placeholder
/// while empty, and an optional refusal tail. The caller supplies already-windowed
/// text at `width - 2` cells, exactly matching the cursor budget below.
pub(crate) fn paint_bottom_input_slot(
    frame: &mut Frame<'_>,
    surface: Rect,
    row: u16,
    width: u16,
    input: &BottomInputSlot<'_>,
) {
    // Wrapped continuation rows stack upward from the input line, inside the
    // reserved blank rows; anything past the frame top is dropped rather than
    // overwriting chrome above them.
    let above_count = input.above_rows.len() as u16;
    for (index, above) in input.above_rows.iter().enumerate() {
        let offset = above_count - index as u16;
        let Some(y) = row.checked_sub(offset) else {
            break;
        };
        if y == 0 && offset > 0 {
            break;
        }
        put_line(
            frame,
            surface,
            y,
            width,
            &bound_line(
                Line::from(Span::styled(format!("\u{258e} {above}"), style_bold())),
                width as usize,
            ),
        );
    }
    let body = &input.text;
    let placeholder = input.placeholder;
    let cursor_col = input.cursor_col;
    let refusal = input.refusal;
    let prefix = "▎ ";
    let prefix_width = display_width(prefix) as u16;
    let avail = width.saturating_sub(prefix_width) as usize;
    let empty = body.is_empty();
    let shown = if empty {
        fit_placeholder(placeholder, avail)
    } else {
        present_line(body, avail)
    };
    let style = if empty { style_dim() } else { style_bold() };
    let mut spans = vec![
        Span::styled(prefix, style_bold()),
        Span::styled(shown.clone(), style),
    ];
    if let Some(refusal) = refusal {
        // AC-13: the line owns its refusal. It paints as a dim tail on the input
        // line itself — the refusal only ever sets on a draft that is empty after
        // trim, so it never crowds out real text.
        let room = avail.saturating_sub(display_width(&shown) + 1);
        spans.push(Span::styled(
            format!(" {}", present_line(refusal, room)),
            style_dim(),
        ));
    }
    put_line(
        frame,
        surface,
        row,
        width,
        &bound_line(Line::from(spans), width as usize),
    );
    let caret_row = row
        .checked_sub(input.cursor_row_offset.min(above_count))
        .unwrap_or(row);
    place_edit_cursor(
        frame,
        local_rect(
            surface,
            Rect::new(
                prefix_width.min(width.saturating_sub(1)),
                caret_row,
                width.saturating_sub(prefix_width),
                1,
            ),
        ),
        cursor_col,
    );
}

/// Paint a shared input-slot message in its reserved blank row, never over the cursor.
fn paint_bottom_input_message(
    frame: &mut Frame<'_>,
    surface: Rect,
    row: u16,
    width: u16,
    message: &str,
) {
    put_line(
        frame,
        surface,
        row,
        width,
        &bound_line(
            Line::from(Span::styled(
                present_line(message, width as usize),
                style_reverse_bold(),
            )),
            width as usize,
        ),
    );
}

/// Rows beyond the status row that an idle context needs to wrap rather than truncate.
///
/// The reservation depends only on the context itself, never on transient state: a status
/// message, the palette, Help, a picker, or a confirmation card leaves the list height
/// unchanged. Only surfaces that already own the bottom rows keep the single status line:
/// the task page and its editors size their content against the standard footer, and a
/// bottom input slot (search, quick-add) reserves its own rows.
pub(super) fn idle_context_extra_rows(model: &QueueFrameModel<'_>, geo: &TierGeometry) -> u16 {
    let owns_bottom = matches!(
        model.overlay,
        QueueOverlay::TaskPage { .. }
            | QueueOverlay::EditTitle { .. }
            | QueueOverlay::EditNotes { .. }
    ) || bottom_input_slot(&model.overlay).is_some();
    if owns_bottom || geo.status_row.is_none() {
        return 0;
    }
    let rows = if model.projects_index && !model.has_update_notice {
        // The index names the cursor row's path; reserve for the longest so moving the
        // cursor never resizes the list under it, also not to the projects of another Home.
        let others = model.all.into_iter().flat_map(|all| {
            let others = all.homes.iter().filter(|home| home.home != all.own);
            others.flat_map(|home| {
                (0..home.frame.projects.len()).map(|cursor| index_path_of(model, home, cursor))
            })
        });
        (0..model.projects.len().max(1))
            .map(|cursor| index_path(model, cursor))
            .chain(others)
            .map(|mut context| {
                push_pinned_search(model, &mut context);
                idle_context_rows(&context, geo.row_width).len()
            })
            .chain(
                model
                    .title_edit_path
                    .map(|path| path_context(model, path))
                    .map(|path| idle_context_rows(&path, geo.row_width).len()),
            )
            .max()
            .unwrap_or(1) as u16
    } else {
        idle_context_rows(&idle_context(model), geo.row_width).len() as u16
    };
    // Moving through an open project picker names one project's checkouts after another's.
    let picked = model.env.picked.as_ref().map_or(0, |(_, longest)| {
        idle_context_rows(longest, geo.row_width).len() as u16
    });
    let reserve = model.reserve_context.as_ref().map_or(0, |context| {
        let mut context = context.clone();
        push_pinned_search(model, &mut context);
        idle_context_rows(&context, geo.row_width).len() as u16
    });
    rows.max(reserve)
        .max(picked)
        .saturating_sub(1)
        .min(geo.viewport_height.saturating_sub(1))
}

/// The idle context wrapped at the row width, each row led by the status line's one-cell
/// indent.
fn idle_context_rows(idle: &str, width: u16) -> Vec<String> {
    let room = (width as usize).saturating_sub(1).max(1);
    wrapped_rows(idle.trim_start(), room)
        .into_iter()
        .map(|row| format!(" {row}"))
        .collect()
}

pub(super) fn idle_context(model: &QueueFrameModel<'_>) -> String {
    if let Some(path) = model.title_edit_path {
        return path_context(model, path);
    }
    if let Some((picked, _)) = &model.env.picked {
        return format!(" {picked}");
    }
    let mut context = if model.projects_index && !model.has_update_notice {
        // The index's status row names the selected project's full path; rows carry
        // only the basename. A release notice owns the idle slot on every surface.
        index_selected_path(model)
    } else {
        model.context.clone()
    };
    push_pinned_search(model, &mut context);
    context
}

/// A pinned board query rides the idle context (` · /query`).
fn push_pinned_search(model: &QueueFrameModel<'_>, context: &mut String) {
    if model.search_pinned && !model.search_query.trim().is_empty() {
        context.push_str(" · /");
        context.push_str(model.search_query.trim());
    }
}

/// The projects index's idle status: the selected row's stored path, so same-named
/// projects stay distinguishable without crowding the rows.
fn index_selected_path(model: &QueueFrameModel<'_>) -> String {
    index_path(model, model.projects_cursor)
}

/// Where the project of index row `cursor` is, and how the machines of the board are doing.
fn index_path(model: &QueueFrameModel<'_>, cursor: usize) -> String {
    if let Some(all) = model.all {
        let own = all.homes.iter().find(|home| home.home == all.own);
        return match own {
            Some(own) => index_path_of(model, own, cursor),
            None => format!(" all projects{}", all.standing),
        };
    }
    let row = model.projects.get(cursor);
    let mut context = row
        .map(|row| path_context(model, &row.path))
        .unwrap_or_default();
    if let Some(links) = model.env.links_status() {
        let separator = if context.is_empty() { " " } else { " · " };
        context.push_str(&format!("{separator}{links}"));
    }
    context
}

/// The same on the list of all Homes, for a project of `home`.
fn index_path_of(model: &QueueFrameModel<'_>, home: &HomeFrame<'_>, cursor: usize) -> String {
    let standing = model.all.map_or("", |all| all.standing.as_str());
    match home.frame.projects.get(cursor) {
        Some(row) => {
            let path = path_context(&home.frame, &row.path);
            format!(" {} ·{path}{standing}", home.name)
        }
        None => format!(" all projects{standing}"),
    }
}

/// Where the project at `path` is, as the idle status row names it.
fn path_context(model: &QueueFrameModel<'_>, path: &str) -> String {
    format!(" {}", model.env.project_path(path))
}

/// The status line, plus the `ctrl+u undo` control's (column, width) inside it when the
/// delete-recovery notice actually painted one that survived clipping.
///
/// `undo_offset` is the column the caller's own composition put
/// [`crate::ui::board::DELETE_NOTICE_UNDO`] at inside `message` (see
/// [`QueueFrameModel::status_undo_offset`]), not a position this function locates itself:
/// `message` is partly user text (the deleted task's title), so a `find` for the control's
/// literal words here would resolve to whichever occurrence came first in that text rather
/// than the one actually painted. The one thing this function still verifies is that the
/// control survived the row's own width clipping, exactly as the pre-fix code did for a
/// control it had located by search.
pub(super) fn paint_status_line(
    message: Option<&str>,
    undo_offset: Option<usize>,
    undo_width: Option<usize>,
    idle: &str,
    width: u16,
    hint: Option<StatusHint<'_>>,
) -> (Line<'static>, Option<(u16, u16)>) {
    let (left, left_style, undo_hit) = if let Some(msg) = message {
        let text = format!(" {msg}");
        let shown = present_line(&text, width as usize);
        let control_w = undo_width.unwrap_or_default();
        // The leading space `text` adds ahead of `message` shifts the offset by one column.
        let undo_hit = undo_offset.and_then(|offset| {
            let x = offset.saturating_add(1);
            if x.saturating_add(control_w) <= display_width(&shown) {
                Some((x as u16, control_w as u16))
            } else {
                None
            }
        });
        (shown, strip_color(style_bold()), undo_hit)
    } else {
        (present_line(idle, width as usize), style_dim(), None)
    };
    let left_w = display_width(&left);
    // The left text always wins the row. The hint drops its crumb first, then its keys.
    let right = hint.and_then(|hint| {
        let fits = |text: &str| left_w + 2 + display_width(text) < width as usize;
        let with_crumb = hint
            .crumb
            .map(|crumb| {
                if hint.keys.is_empty() {
                    crumb.to_string()
                } else {
                    format!("{crumb}    {}", hint.keys)
                }
            })
            .filter(|text| fits(text));
        with_crumb
            .or_else(|| (!hint.keys.is_empty() && fits(hint.keys)).then(|| hint.keys.to_string()))
    });
    let right_w = right.as_deref().map(display_width).unwrap_or(0);
    let trailing = usize::from(right.is_some());
    let pad_w = (width as usize)
        .saturating_sub(left_w)
        .saturating_sub(right_w)
        .saturating_sub(trailing);
    let mut spans = vec![
        Span::styled(left, left_style),
        Span::styled(" ".repeat(pad_w), style_plain()),
    ];
    if let Some(right) = right {
        spans.push(Span::styled(right, style_dim()));
        spans.push(Span::styled(" ", style_plain()));
    }
    (bound_line(Line::from(spans), width as usize), undo_hit)
}

/// The row label: `#thread · project`, each part only when its flag is set.
pub(super) fn row_label(
    task: &Task,
    thread: bool,
    project: bool,
    names: &crate::scope::ProjectNames<'_>,
) -> String {
    let thread = thread
        .then(|| task.thread.as_deref().map(|name| format!("#{name}")))
        .flatten();
    let project = project.then(|| match &task.scope {
        TaskScope::Project { path } => names
            .title(path)
            .unwrap_or_else(|| short_project(path))
            .to_string(),
        TaskScope::Global => "desk".to_string(),
    });
    fit_row_meta(None, None, thread, project)
}

/// Keep the genuine project/thread attribution intact. Relative ages belong to task-page
/// information, not task rows, so metadata has no fixed age reserve or artificial cap.
pub(super) fn fit_row_meta(
    assignee: Option<String>,
    base: Option<String>,
    thread: Option<String>,
    project: Option<String>,
) -> String {
    [assignee, base, thread, project]
        .into_iter()
        .flatten()
        .filter(|value| !value.is_empty())
        .collect::<Vec<_>>()
        .join(" · ")
}
