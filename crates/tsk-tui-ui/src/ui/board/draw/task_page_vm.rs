//! Task-page overlay view-model builder.

use std::path::Path;

use uuid::Uuid;

use crate::domain::{CheckoutMode, HumanStatus, TaskScope};
use crate::ui::capture::CaptureField;
use crate::ui::edit::{
    escaped_line_window, wrap_text_line_count, wrap_text_lines, wrapped_draft_rows,
    wrapped_edit_rows,
};
use crate::ui::present_line;
use crate::ui::render::{self, FormDropdown, QueueOverlay};
use crate::ui::terminal_text;
use crate::ui::tier;

use super::super::model::{BoardForm, BoardInputMode, BoardModel};
use super::task_page_rows::{artifact_page_rows, block_page_rows, trail_page_rows};

/// Build the task page's paint payload from the open task form. View mode wraps the notes
/// draft and windows it by the page scroll; field edits reuse the form's cursor windowing.
pub(super) fn build_task_page_overlay<'a>(
    model: &'a BoardModel,
    form: &'a BoardForm,
    geo: &tier::TierGeometry,
    scope_dropdown: Option<FormDropdown<'a>>,
    column: bool,
) -> QueueOverlay<'a> {
    let width = geo.row_width as usize;
    let bound_task = form.task_id().and_then(|id| model.snapshot.task(id));
    // The section consumes extracted, word-wrapped step views, never the raw storage. The
    // reserved width is the scrollbar-safe content width less the step glyph and trailing
    // pad, matching Notes' no-truncation behavior.
    let step_text_width = width.saturating_sub(8);
    form.steps.text_width.set(step_text_width);
    // Task-edit removals are staged, not durable, but they immediately leave the rendered
    // list. Keep the task's source index only in the session state, then derive this compact
    // visible list so the renderer never receives a row it must hide conditionally.
    let mut step_views: Vec<render::StepView> = bound_task
        .map(|task| {
            task.steps
                .iter()
                .filter(|step| !form.steps.removals.contains(&step.id))
                .map(|step| render::StepView {
                    done: step.done,
                    inserted: false,
                    rows: crate::ui::edit::wrap_text_lines(&step.text, step_text_width)
                        .into_iter()
                        .map(|row| row.into_owned())
                        .collect(),
                })
                .collect()
        })
        .unwrap_or_default();
    for text in &form.steps.pending_adds {
        step_views.push(render::StepView {
            done: false,
            inserted: false,
            rows: crate::ui::edit::wrap_text_lines(text, step_text_width)
                .into_iter()
                .map(|row| row.into_owned())
                .collect(),
        });
    }
    let stored_step_count = step_views.len();
    // Existing-step edits are task-session drafts. Paint every parked draft first, then the
    // active row over it. Only the active EditStep mode receives cursor metadata, so moving to
    // Title, Notes, Thread, or Scope leaves the changed step visible without a second cursor.
    if let Some(task) = bound_task {
        for (visible, step) in task
            .steps
            .iter()
            .filter(|step| !form.steps.removals.contains(&step.id))
            .enumerate()
        {
            if let Some(draft) = form.steps.drafts.get(&step.id) {
                let (rows, _, _) = wrapped_edit_rows(draft, step_text_width);
                step_views[visible].rows = rows;
            }
        }
    }
    let inline_step_editor = form.steps.editor.as_ref().and_then(|editor| {
        let index = match editor.rename {
            Some(step_id) => bound_task?
                .steps
                .iter()
                .filter(|step| !form.steps.removals.contains(&step.id))
                .position(|step| step.id == step_id)?,
            // A positioned add row paints directly below its anchor; otherwise it trails.
            None => editor
                .insert_after
                .and_then(|anchor| {
                    bound_task?
                        .steps
                        .iter()
                        .filter(|step| !form.steps.removals.contains(&step.id))
                        .position(|step| step.id == anchor)
                })
                .map_or(step_views.len(), |anchor| anchor + 1),
        };
        let (rows, cursor_row, cursor_col) = wrapped_edit_rows(&editor.buffer, step_text_width);
        if editor.rename.is_some() {
            step_views[index].rows = rows;
        } else {
            let inserted = index < step_views.len();
            step_views.insert(
                index,
                render::StepView {
                    done: false,
                    rows,
                    inserted,
                },
            );
        }
        (model.input_mode() == BoardInputMode::EditStep).then_some(render::InlineStepEditor {
            index,
            cursor_row: u16::try_from(cursor_row).unwrap_or(u16::MAX),
            cursor_col: u16::try_from(cursor_col).unwrap_or(u16::MAX),
            refusal: editor.refusal.as_deref(),
        })
    });
    // The page cursor stores source indices, while the overlay only carries visible rows.
    // Translate at the boundary, so a staged removal cannot make the selector jump to a
    // different stored step just because its former array slot disappeared.
    let visible_step_index = |source_index: usize| {
        if let Some(task) = bound_task {
            task.steps
                .iter()
                .enumerate()
                .filter(|(_, step)| !form.steps.removals.contains(&step.id))
                .position(|(index, _)| index == source_index)
        } else {
            // Capture steps are locally staged, so their cursor is already an index into the
            // rendered pending-add rows rather than a source index in a bound task.
            (source_index < stored_step_count).then_some(source_index)
        }
    };
    // Cursor state uses source indices, so keep the recorded row counts source-aligned too.
    // Staged removals occupy zero rows; the active add row is not addressable by this cursor.
    let mut visible_counts = step_views
        .iter()
        .filter(|step| !step.inserted)
        .take(stored_step_count)
        .map(|step| step.rows.len().max(1));
    form.steps.row_counts.replace(
        bound_task
            .map(|task| {
                task.steps
                    .iter()
                    .map(|step| {
                        if form.steps.removals.contains(&step.id) {
                            0
                        } else {
                            visible_counts.next().unwrap_or(1)
                        }
                    })
                    .collect()
            })
            .unwrap_or_default(),
    );
    // Thread and Due edit in the footer's one-line input, each with its own refusal.
    let footer_text_field = match model.input_mode() {
        BoardInputMode::EditThread => {
            Some((&form.thread, "thread…", form.thread_refusal.as_deref()))
        }
        BoardInputMode::EditDue => Some((&form.due, "YYYY-MM-DD", form.due_refusal.as_deref())),
        _ => None,
    };
    let bottom_input = footer_text_field.map(|(draft, placeholder, message)| {
        let avail = (geo.row_width as usize).saturating_sub(2);
        let (text, cursor_col) = escaped_line_window(draft, avail);
        crate::ui::render::BottomInputSlot {
            text,
            cursor_col,
            placeholder,
            refusal: None,
            above_rows: Vec::new(),
            cursor_row_offset: 0,
            // The input sits where the status row was: with no refusal of its own, the row above
            // it carries the board's message.
            message: message.or_else(|| model.message()),
        }
    });
    // A notes edit always keeps one row: the layout reserves it (the section caps
    // around it), so an active edit can never be scrolled/clamped out of the frame.
    // A wide column's height already reflects the shared footer's input slot.
    let page_geo = if column {
        *geo
    } else {
        render::bottom_input_geometry(*geo, bottom_input.is_some())
    };
    let status = bound_task
        .map(|task| task.status)
        .unwrap_or(HumanStatus::Ready);
    // AC-8: an archived task's header slot reads `archived` in place of the status word.
    let status_word = match bound_task {
        Some(task) if task.archived => "archived",
        _ => match status {
            HumanStatus::Open => "open",
            HumanStatus::Ready => "ready",
            HumanStatus::Started => "started",
            HumanStatus::Blocked => "blocked",
            HumanStatus::Review => "review",
            HumanStatus::Done => "done",
        },
    };
    let glyph = bound_task
        .map(|task| render::task_status_glyph(task, model.snapshot.tasks()))
        .unwrap_or_else(|| render::status_glyph(status));

    // Meta footer: assignee · base · thread · scope. The PAPER TRAIL carries when the task was
    // created and last changed. The identifier belongs in the header, so it never competes with
    // footer hits.
    // A wide column moves the project up into its header slot: the scope footer paints only
    // while the edit session can change it, so its control stays reachable by mouse.
    let editing_session = !form.is_task() || form.editing || model.open_field_edit().is_some();
    let show_scope = !column || editing_session;
    let meta_scope = if show_scope {
        match &form.scope {
            TaskScope::Project { path } => model.project_name(Path::new(path)),
            TaskScope::Global => "desk".to_string(),
        }
    } else {
        String::new()
    };
    let meta_scope_width = u16::try_from(render::display_width(&meta_scope)).unwrap_or(u16::MAX);
    let mut meta = String::new();
    let capture_form = !form.is_task();
    let shown_assignee = if capture_form || (form.is_task() && form.editing) {
        form.assignee.as_ref().map(|assignee| assignee.name.clone())
    } else {
        bound_task.and_then(|task| task.assignee.clone())
    };
    // View mode offers the quick picker on an unassigned task: a clickable `+ assign` in the
    // assignee slot, but only when a profile exists to choose. The peek never paints it.
    let assignee_segment = shown_assignee
        .map(|assignee| render::assignee_handle(&assignee))
        .or_else(|| {
            (capture_form || (form.is_task() && form.editing)).then(|| "assignee".to_string())
        })
        .or_else(|| {
            (bound_task.is_some_and(|task| !task.is_notice()) && !model.agent_names.is_empty())
                .then(|| "+ assign".to_string())
        });
    let meta_assignee_x = assignee_segment.as_ref().map(|_| 0);
    let meta_assignee_width = assignee_segment
        .as_deref()
        .map(render::display_width)
        .and_then(|width| u16::try_from(width).ok())
        .unwrap_or(0);
    if let Some(segment) = assignee_segment {
        meta.push_str(&segment);
    }

    if let Some(segment) = model.env_field(form, bound_task) {
        if !meta.is_empty() {
            meta.push_str(" · ");
        }
        meta.push_str(&segment);
    }

    let shown_base = if capture_form || (form.is_task() && form.editing) {
        form.base.as_deref()
    } else {
        bound_task.and_then(|task| task.base.as_deref())
    };
    let show_base = capture_form || bound_task.is_some_and(|task| !task.is_notice());
    let base_segment = show_base.then(|| {
        shown_base.map_or_else(
            || {
                let scope = if capture_form || form.editing {
                    &form.scope
                } else {
                    bound_task.map_or(&form.scope, |task| &task.scope)
                };
                let default = match scope {
                    TaskScope::Project { path } => model.default_branch_name(Path::new(path)),
                    TaskScope::Global => "default".to_string(),
                };
                if default == "default" {
                    "⎇ default".to_string()
                } else {
                    format!("⎇ {default} (default)")
                }
            },
            |base| format!("⎇ {}", terminal_text(base)),
        )
    });
    let meta_base_x = base_segment.as_ref().map(|_| {
        u16::try_from(render::display_width(&meta) + usize::from(!meta.is_empty()) * 3)
            .unwrap_or(u16::MAX)
    });
    let meta_base_width = base_segment
        .as_deref()
        .map(render::display_width)
        .and_then(|width| u16::try_from(width).ok())
        .unwrap_or(0);
    if let Some(segment) = base_segment {
        if !meta.is_empty() {
            meta.push_str(" · ");
        }
        meta.push_str(&segment);
    }

    // `after T202, T205` beside the base, hidden when empty outside an edit session; the
    // read-only `before T203` follows, derived from the other tasks' `after`.
    let editing_links = capture_form || (form.is_task() && form.editing);
    let (shown_after, shown_ids): (&[u64], &[Uuid]) = match bound_task {
        _ if editing_links => (&form.after, &form.after_ids),
        Some(task) => (&task.after, &task.after_ids),
        None => (&[], &[]),
    };
    let named = render::prerequisites(&[], shown_ids, model.snapshot.tasks());
    let named: Vec<String> = named.iter().map(|it| it.name.to_string()).collect();
    let after_segment = if !shown_after.is_empty() || !named.is_empty() {
        let numbered = shown_after.iter().map(|number| format!("T{number}"));
        let after: Vec<String> = numbered.chain(named).collect();
        Some(format!("after {}", after.join(", ")))
    } else {
        editing_links.then(|| "after".to_string())
    };
    let before_segment = bound_task
        .filter(|_| !capture_form)
        .map(|task| render::before_numbers(task, model.snapshot.tasks()))
        .filter(|before| !before.is_empty())
        .map(|before| {
            format!(
                "before {}",
                before
                    .iter()
                    .map(|number| format!("T{number}"))
                    .collect::<Vec<_>>()
                    .join(", ")
            )
        });
    // `due 2026-11-30` after the base. Like `after`, an edit session shows the draft, and a
    // bare `due` when it is empty so the field stays in reach.
    let due_segment = if editing_links {
        let draft = form.due.value().trim();
        Some(if draft.is_empty() {
            "due".to_string()
        } else {
            format!("due {}", terminal_text(draft))
        })
    } else {
        bound_task
            .and_then(|task| task.due.as_deref())
            .map(|due| format!("due {}", terminal_text(due)))
    };
    // `checkout branch` after the base, only where the task itself says it; an edit session keeps a
    // bare `checkout` in reach.
    let shown_checkout = match bound_task {
        _ if editing_links => form.checkout,
        Some(task) => task.checkout,
        None => None,
    };
    let checkout_segment = match shown_checkout {
        Some(checkout) => Some(format!("checkout {}", checkout.name())),
        None => editing_links.then(|| "checkout".to_string()),
    };
    for segment in [checkout_segment, due_segment, after_segment, before_segment]
        .into_iter()
        .flatten()
    {
        if !meta.is_empty() {
            meta.push_str(" · ");
        }
        meta.push_str(&segment);
    }

    let shown_thread = if capture_form || (form.is_task() && form.editing) {
        Some(form.thread.value())
    } else {
        bound_task.and_then(|task| task.thread.as_deref())
    };
    let thread_segment = if bound_task.is_some() || capture_form {
        if let Some(thread) = shown_thread.filter(|thread| !thread.is_empty()) {
            Some(format!("#{}", terminal_text(thread)))
        } else if capture_form
            || (form.is_task() && form.editing)
            || matches!(
                model.input_mode(),
                BoardInputMode::EditTitle
                    | BoardInputMode::EditNotes
                    | BoardInputMode::SelectThread
                    | BoardInputMode::EditThread
                    | BoardInputMode::SelectDue
                    | BoardInputMode::EditDue
                    | BoardInputMode::EditScope
                    | BoardInputMode::EditAssignee
                    | BoardInputMode::FormDropdown
            )
        {
            Some("thread".to_string())
        } else {
            None
        }
    } else {
        None
    };
    let thread_slot_width = thread_segment
        .as_deref()
        .map(render::display_width)
        .map(|width| u16::try_from(width).unwrap_or(u16::MAX));
    if let Some(segment) = thread_segment {
        if !meta.is_empty() {
            meta.push_str(" · ");
        }
        meta.push_str(&segment);
    }

    if !meta_scope.is_empty() && !meta.is_empty() {
        meta.push_str(" · ");
    }
    let meta_scope_x = u16::try_from(render::display_width(&meta)).unwrap_or(u16::MAX);
    if !meta_scope.is_empty() {
        meta.push_str(&meta_scope);
    }
    // Header: indent + glyph + the WRAPPED title rows + right-aligned status word
    // on row 0. A long title wraps onto further bold rows indented under the
    // glyph instead of truncating; edit mode wraps the draft with its cursor.
    // The uniform budget keeps every row's wrap identical.
    let editing_title = model.input_mode() == BoardInputMode::EditTitle;
    let header_identifier = (!editing_title)
        .then(|| bound_task.and_then(|task| task.board_identifier()))
        .flatten();
    let mut header_rows: Vec<String> = Vec::new();
    let mut title_cursor = None;
    // The wide column paints its own two-row header (`draw_task_column`), so the in-page
    // header rows are only built for the single-pane page that actually consumes them.
    if !column {
        let word_cells = status_word.chars().count() + 1;
        let identifier_cells = header_identifier
            .as_deref()
            .map(render::display_width)
            .unwrap_or(0);
        let title_avail = width
            .saturating_sub(4 + word_cells + identifier_cells + usize::from(identifier_cells > 0));
        // The header may grow only inside the page body: it must stop one row short
        // of the lowest chrome row with one note row still living under it, or a
        // pathological title would eat the page (and the painter's chrome).
        let page_bottom = [page_geo.rule_row, page_geo.status_row, page_geo.verb_row]
            .into_iter()
            .flatten()
            .min()
            .unwrap_or(page_geo.height);
        let footer_rows = wrap_text_line_count(&meta, width.saturating_sub(2));
        let footer_rows = u16::try_from(footer_rows)
            .unwrap_or(u16::MAX)
            .min(page_bottom.saturating_sub(3));
        let header_cap = page_bottom
            .saturating_sub(footer_rows.saturating_add(2))
            .max(1) as usize;
        form.title_wrap_width.set(title_avail);
        if editing_title {
            let (mut rows, cursor_row, cursor_col) = wrapped_edit_rows(&form.title, title_avail);
            let overflowed = rows.len() > header_cap;
            rows.truncate(header_cap);
            if overflowed {
                if let Some(last) = rows.last_mut() {
                    *last = present_line(last, title_avail.saturating_sub(1));
                }
            }
            for (offset, segment) in rows.iter().enumerate() {
                if offset == 0 {
                    header_rows.push(format!("{glyph} {segment}"));
                } else {
                    header_rows.push(segment.clone());
                }
            }
            // A caret hidden below the cap parks at the END of the last shown row:
            // its own hidden column would otherwise paint an unrelated position on
            // the ellipsis row.
            let shown_cursor_row = cursor_row.min(rows.len().saturating_sub(1));
            let shown_cursor_col = if cursor_row > shown_cursor_row {
                rows.last()
                    .map(|last| render::display_width(last))
                    .unwrap_or(0)
            } else {
                cursor_col
            };
            title_cursor = Some((
                u16::try_from(shown_cursor_row).unwrap_or(u16::MAX),
                u16::try_from(shown_cursor_col).unwrap_or(u16::MAX),
            ));
        } else {
            let mut rows: Vec<String> = wrap_text_lines(form.title.value(), title_avail)
                .into_iter()
                .map(|row| row.into_owned())
                .collect();
            let overflowed = rows.len() > header_cap;
            rows.truncate(header_cap);
            if overflowed {
                if let Some(last) = rows.last_mut() {
                    *last = present_line(last, title_avail.saturating_sub(1));
                }
            }
            for (offset, row) in rows.iter().enumerate() {
                if offset == 0 {
                    header_rows.push(format!("{glyph} {row}"));
                } else {
                    header_rows.push(row.clone());
                }
            }
        }
    }
    let lay = if column {
        render::task_column_layout_with_meta(&page_geo, &meta)
    } else {
        render::task_page_layout_with_meta(&page_geo, header_rows.len().max(1) as u16, &meta)
    };
    // The renderer and input reducer share this viewport size for page scrolling.
    form.steps.window_rows.set(lay.notes_rows as usize);

    // View mode supplies every wrapped note row; Notes edit mode wraps too, with the
    // caret mapped into wrapped coordinates. The shared page painter combines that
    // stream with the steps, then windows it once against the fixed viewport.
    // Wrap at the width the painter can show WHOLE: the content region less its
    // two-cell gutter and one further reserved cell, taken in the scrollbar state
    // (content_width - 3 there), so an overflowing page never re-wraps rows that
    // were already painted -- and no wrapped row ever ends in the presenter's … .
    let notes_width = width.saturating_sub(6);
    let want = lay.notes_rows as usize;
    let editing_notes = model.input_mode() == BoardInputMode::EditNotes;
    let (mut notes_rows, notes_cursor, more_lines, notes_scroll) = if editing_notes {
        let (all_rows, cursor_row, cursor_column) = wrapped_edit_rows(&form.notes, notes_width);
        // Explicit pointer scrolling may leave the caret offscreen to reach steps.
        // Typing or moving the caret restores automatic following.
        let follow = if form.manual_page_scroll {
            form.notes_scroll
        } else {
            form.notes_scroll.clamp(
                cursor_row.saturating_sub(want.saturating_sub(1)),
                cursor_row,
            )
        };
        (
            all_rows,
            (!form.manual_page_scroll).then_some((
                u16::try_from(cursor_row).unwrap_or(u16::MAX),
                u16::try_from(cursor_column).unwrap_or(u16::MAX),
            )),
            0,
            follow,
        )
    } else if form.notes.value().trim().is_empty() {
        (Vec::new(), None, 0, form.notes_scroll)
    } else {
        (
            wrapped_draft_rows(&form.notes, notes_width),
            None,
            0,
            form.notes_scroll,
        )
    };
    if !editing_notes {
        if let Some(dispatch) = bound_task.and_then(|task| task.dispatch.as_ref()) {
            if !notes_rows.is_empty() {
                notes_rows.push(String::new());
            }
            let when = render::format_age(model.now(), dispatch.at);
            let in_folder =
                bound_task.is_some_and(|task| model.dispatched_in_folder.contains(&task.id));
            let mut dispatch_lines = vec![
                if dispatch.cleaned {
                    "dispatch · cleaned".to_string()
                } else {
                    "dispatch".to_string()
                },
                if in_folder {
                    format!("project folder {}", terminal_text(&dispatch.worktree))
                } else if dispatch.cleaned {
                    format!("worktree removed · {}", terminal_text(&dispatch.worktree))
                } else {
                    format!("worktree {}", terminal_text(&dispatch.worktree))
                },
                format!("branch {}", terminal_text(&dispatch.branch)),
            ];
            if let Some(base) = dispatch.base.as_ref() {
                let commit = dispatch
                    .base_commit
                    .as_deref()
                    .map(|commit| commit.chars().take(7).collect::<String>());
                dispatch_lines.push(match commit {
                    Some(commit) => format!("from {} @ {commit}", terminal_text(base)),
                    None => format!("from {}", terminal_text(base)),
                });
            }
            dispatch_lines.push(format!("when {when} ago"));
            // The agent stays where it was launched, whatever the task says by now.
            let asked = bound_task.and_then(|task| task.checkout);
            let there = match in_folder {
                true => CheckoutMode::Branch,
                false => CheckoutMode::Worktree,
            };
            if let Some(asked) = asked.filter(|asked| !dispatch.cleaned && *asked != there) {
                dispatch_lines.push(format!("checkout {} counts after a cleanup", asked.name()));
            }
            for line in dispatch_lines {
                notes_rows.extend(
                    wrap_text_lines(&line, notes_width)
                        .into_iter()
                        .map(|row| row.into_owned()),
                );
            }
        }
    }
    // A blocked task leads its page with the BLOCKED section, a task in review with the REVIEW
    // section, outside an edit session.
    let (mut block_rows, mut block_stops, block_cursor) = match bound_task {
        Some(task) if !editing_session && super::super::block::has_open_section(task) => {
            block_page_rows(model, form, task, notes_width)
        }
        _ => (Vec::new(), Vec::new(), None),
    };
    // The ARTIFACTS section follows it, or leads the page of a task with no open section.
    if let Some(task) = bound_task.filter(|task| !editing_session && !task.is_notice()) {
        let (rows, stops) = artifact_page_rows(model, form, task, notes_width);
        let start = block_rows.len();
        block_stops.extend(stops.into_iter().map(|(stop, row)| (stop, start + row)));
        block_rows.extend(rows);
    }
    // The task's own form draws the trail, so the wide task column paints it too, through an
    // edit session as well (the page body never jumps as one starts or ends).
    let (trail_rows, trail_stops) = match bound_task.filter(|task| !task.is_notice()) {
        Some(task) => trail_page_rows(model, form, task, notes_width),
        None => (Vec::new(), Vec::new()),
    };
    let step_rows: usize = step_views.iter().map(|step| step.rows.len().max(1)).sum();
    // Match the painter's stream exactly: it always paints one notes row and a trailing
    // `+ step` row, even when both stored notes and stored steps are empty.
    let content = render::page_content_layout(
        block_rows.len() + notes_rows.len().max(1),
        step_rows + 1,
        trail_rows.len(),
        lay.notes_rows,
    );
    form.block.rows.replace(
        block_stops
            .into_iter()
            .chain(
                trail_stops
                    .into_iter()
                    .map(|(stop, row)| (stop, content.trail_start + row)),
            )
            .collect(),
    );
    // The reply box's caret stays in view while it is typed into.
    let notes_scroll = match block_cursor {
        Some((row, _)) if !form.manual_page_scroll => notes_scroll
            .clamp(row.saturating_sub(want.saturating_sub(1)), row)
            .min(content.max_scroll),
        _ => notes_scroll,
    };
    form.notes_max_scroll.set(content.max_scroll);
    form.steps.content_start.set(content.steps_start);
    form.notes_width.set(notes_width);

    let focus = match model.input_mode() {
        BoardInputMode::EditTitle => Some(CaptureField::Title),
        BoardInputMode::EditNotes => Some(CaptureField::Notes),
        BoardInputMode::SelectThread | BoardInputMode::EditThread => Some(CaptureField::Thread),
        BoardInputMode::SelectDue | BoardInputMode::EditDue => Some(CaptureField::Due),
        BoardInputMode::SelectBase => Some(CaptureField::Base),
        BoardInputMode::SelectCheckout => Some(CaptureField::Checkout),
        BoardInputMode::SelectEnv => Some(CaptureField::Env),
        BoardInputMode::SelectAfter => Some(CaptureField::After),
        BoardInputMode::EditScope => Some(CaptureField::Scope),
        BoardInputMode::EditAssignee => Some(CaptureField::Assignee),
        BoardInputMode::FormDropdown => Some(form.focus),
        _ => None,
    };

    let scope_dropdown = scope_dropdown.map(|mut dropdown| {
        let field_x = match dropdown.field {
            CaptureField::Assignee => meta_assignee_x.unwrap_or(0),
            CaptureField::Base => meta_base_x.unwrap_or(0),
            CaptureField::Scope => meta_scope_x,
            _ => 0,
        };
        dropdown.anchor_x = 2u16.saturating_add(field_x);
        dropdown
    });

    QueueOverlay::TaskPage {
        header_rows,
        header_identifier,
        header_identifier_task: (!editing_title).then(|| form.task_id()).flatten(),
        title_cursor,
        status_word,
        notes_rows,
        notes_cursor,
        more_lines,
        step_views,
        stored_step_count,
        step_cursor: form.steps.cursor.and_then(visible_step_index),
        step_add_selected: form.steps.add_selected,
        step_scroll: notes_scroll,
        step_marked: form.steps.delete_mark.and_then(visible_step_index),
        inline_step_editor,
        block_rows,
        block_cursor,
        trail_rows,
        bottom_input,
        meta,
        meta_assignee_x,
        meta_assignee_width,
        meta_base_x,
        meta_base_width,
        meta_scope_x,
        meta_scope_width,
        thread_slot_width,
        focus,
        scope_dropdown,
    }
}
