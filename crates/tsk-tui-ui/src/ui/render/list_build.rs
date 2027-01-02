//! Queue list row construction and viewport-deferred task layout.

use ratatui_core::text::{Line, Span};
use uuid::Uuid;

use crate::ui::display_width;
use crate::ui::queue::{GroupBy, QueueSection, SectionKind};
use crate::ui::tier::TierGeometry;

use super::chrome::{fit_row_meta, row_label};
use super::list::{
    detail_lines_for_task, live_line_row_count, live_line_rows, row_reply_rows, BuiltListRows,
    DeferredTask, ListRow, RowBuild, RowFlags, HIDDEN_MESSAGE_MARKER,
};
use super::primitives::paint_bounded_line;
use super::projects_index::{
    paint_closed_hint, paint_empty_hint, paint_group_header, paint_index_header, paint_project_row,
    paint_rail_row_lines, paint_section_header, rail_row_layout,
};
use super::row::{
    assignee_handle, labelled_row_layout, paint_labelled_task_row_lines, row_artifact_label,
    row_due_label, row_live_line, row_step_label, row_wait_label_linked, task_row_cells,
    FrameLinks, TaskRowPaint,
};
use super::types::{BoardSurface, QueueFrameModel, QueueOverlay};
use super::{style_dim, task_status_glyph};

/// Push one task's rows: its wrapped title and label, its live line, and an open reply box or
/// peek under it.
pub(super) fn push_task_rows(
    build: &RowBuild<'_, '_>,
    id: Uuid,
    out: &mut Vec<ListRow>,
    selected_idx: &mut Option<usize>,
    anchor_last_idx: &mut Option<usize>,
    flags: RowFlags,
) {
    let RowBuild {
        model,
        geo,
        rail,
        names,
        detail_target,
        reply_caret,
        home,
        ..
    } = *build;
    let RowFlags {
        thread_label,
        dim,
        project_label,
        in_group,
    } = flags;
    let Some(task) = build.links.task(model.tasks, id) else {
        // Stale ids may outlive a snapshot refresh. Skip them without inventing a row.
        return;
    };
    // The row's `#thread · project` label, painted after the title or, when the row
    // is peeked, on the peek's closing line instead, so it never paints twice. That
    // closing line also names the assignee (unless the filter, the `@name` View, or an
    // assignee sub-header already says it) and the base.
    let meta = row_label(
        task,
        model.thread_labels && thread_label,
        project_label,
        names,
    );
    let assignee_label =
        model.assignee_labels && !(in_group && model.view.group == GroupBy::Assignee);
    let due_label = row_due_label(task, model.now);
    // The peek's closing line; only the peeked row paints one.
    let peek_meta = if detail_target == Some(task.id) {
        let peek = fit_row_meta([
            task.assignee
                .as_deref()
                .filter(|_| assignee_label)
                .map(assignee_handle),
            task.base.as_deref().map(|name| format!("⎇ {name}")),
            due_label.clone(),
            row_artifact_label(task),
            Some(meta.clone()),
        ]);
        let peek = model.env.on_row(task.id, peek);
        match home {
            Some(home) => home.label(peek),
            None => peek,
        }
    } else {
        String::new()
    };
    let selected = model.selection_id == Some(task.id)
        && !matches!(
            model.overlay,
            QueueOverlay::ScopeDropdown { .. } | QueueOverlay::AfterPicker(_)
        );
    let marked = model.marked_ids.contains(&task.id);
    // A long title wraps onto continuation lines indented under its own first
    // row; every painted line carries the task's hit target and selection.
    let identifier = task.board_identifier();
    // The live line belongs to its row: every wrapped line is a task line, so a click on
    // it acts on the task and selection follow keeps it in view. The peek replaces it.
    let live_text = (!rail && detail_target != Some(task.id))
        .then(|| row_live_line(task, model.tasks, model.now))
        .flatten();
    // `z` drops the line and leaves a marker in the label, so a waiting message still
    // shows. The rail paints no line either way, so it marks the same rows.
    let hidden_message = model.messages_hidden
        && detail_target != Some(task.id)
        && (live_text.is_some() || (rail && row_live_line(task, model.tasks, model.now).is_some()));
    let live_text = live_text.filter(|_| !model.messages_hidden);
    // Where the row stands in a chain (`waiting on @pi`, `after T202`, `before T5`) leads
    // its label, then step progress, due day, and the artifact count; the peek says the first
    // two in its own lines, so the peek's footer keeps the due day, count, and plain label.
    let row_meta = fit_row_meta([
        row_wait_label_linked(task, model.tasks, || build.links.before(task)),
        row_step_label(task),
        due_label,
        row_artifact_label(task),
        Some(meta.clone()),
    ]);
    let row_meta = model.env.on_row(task.id, row_meta);
    let row_meta = if hidden_message {
        fit_row_meta([Some(row_meta), Some(HIDDEN_MESSAGE_MARKER.to_string())])
    } else {
        row_meta
    };
    let row_meta = match home {
        Some(home) => home.label(row_meta),
        None => row_meta,
    };
    let of = home.map(|home| home.home);
    let label =
        (detail_target != Some(task.id) && !row_meta.is_empty()).then_some(row_meta.as_str());
    // Out of the viewport for now: count the rows the task takes and leave placeholders;
    // the painter builds the styled lines only for the rows it shows.
    let deferrable = detail_target != Some(task.id)
        && !model
            .row_reply
            .is_some_and(|reply| reply.task == task.id && !rail);
    if let Some(deferred) = build.deferred.filter(|_| deferrable) {
        let glyph = task_status_glyph(task, model.tasks);
        let title_rows = if rail {
            rail_row_layout(
                &task.title,
                glyph,
                identifier.as_deref(),
                selected,
                marked,
                geo.row_width,
                0,
                label,
            )
            .row_count()
        } else {
            labelled_row_layout(
                task_row_cells(glyph, identifier.as_deref(), geo, 0),
                &task.title,
                label,
            )
            .row_count()
        };
        let live_rows = live_text.as_deref().map_or(0, |text| {
            live_line_row_count(&crate::ui::terminal_text(text), geo.row_width)
        });
        let count = title_rows + live_rows;
        let start = out.len();
        out.extend((0..count).map(|_| ListRow::Unbuilt {
            home: of,
            id: task.id,
        }));
        if selected {
            *selected_idx = Some(out.len() - 1);
        }
        deferred.borrow_mut().push(DeferredTask {
            start,
            count,
            id: task.id,
            flags,
            home: home.map(|home| home.at),
        });
        return;
    }
    let lines = if rail {
        paint_rail_row_lines(
            task,
            task_status_glyph(task, model.tasks),
            identifier.as_deref(),
            selected,
            marked,
            geo.row_width,
            0,
            label,
        )
    } else {
        paint_labelled_task_row_lines(
            &TaskRowPaint {
                glyph: task_status_glyph(task, model.tasks),
                identifier: identifier.as_deref(),
                title: &task.title,
                selected,
                marked,
                title_bold: false,
                // AC-41: every row of a read-only archived focus paints dim.
                dim: dim || model.rows_dim,
            },
            geo,
            0,
            // Whatever hangs under the row at the `└` column, its live line or its open
            // peek, joins the wrapped title through the gutter.
            live_text.is_some() || detail_target == Some(task.id),
            label,
        )
    };
    let live = live_text
        .map(|text| live_line_rows(&crate::ui::terminal_text(&text), geo.row_width))
        .unwrap_or_default();
    if selected {
        *selected_idx = Some(out.len());
    }
    for painted in lines.into_iter().chain(live) {
        out.push(ListRow::Task {
            home: of,
            id: task.id,
            line: painted.line,
            identifier: painted.identifier,
            content_x: painted.content_x,
            content_width: painted.content_width,
        });
    }
    if selected {
        // Selection follow anchors the whole block, so wrapped title and metadata lines
        // never leave the selected task's tail below the fold.
        *selected_idx = Some(out.len() - 1);
    }
    if let Some(reply) = model
        .row_reply
        .filter(|reply| reply.task == task.id && !rail)
    {
        let (rows, caret) = row_reply_rows(&reply, geo.row_width);
        let first = out.len();
        out.extend(rows);
        if let Some((row, column)) = caret.filter(|_| reply.caret) {
            reply_caret.set(Some((first + row, column)));
        }
        *anchor_last_idx = Some(out.len() - 1);
    }
    if detail_target == Some(task.id) {
        let mut details = detail_lines_for_task(task, model.tasks, geo.row_width, model.now);
        if !peek_meta.is_empty() {
            details.pop();
        }
        for (line, content_x, content_width) in details {
            out.push(ListRow::Detail {
                line,
                content_x,
                content_width,
            });
        }
        *anchor_last_idx = Some(out.len() - 1);
    }
    if detail_target == Some(task.id) && !peek_meta.is_empty() {
        let room = geo.row_width.saturating_sub(9).max(1) as usize;
        for (index, row) in crate::ui::edit::wrap_text_lines(&peek_meta, room)
            .into_iter()
            .enumerate()
        {
            let prefix = if index == 0 { "    └─ " } else { "       " };
            out.push(ListRow::Detail {
                line: Line::from(Span::styled(format!("{prefix}{}", row), style_dim())),
                content_x: 7,
                content_width: display_width(&row) as u16,
            });
        }
        *anchor_last_idx = Some(out.len() - 1);
    }
}

pub(super) fn build_list_rows_inner(
    model: &QueueFrameModel<'_>,
    links: &FrameLinks,
    geo: &TierGeometry,
    rail: bool,
    deferred: Option<&std::cell::RefCell<Vec<DeferredTask>>>,
) -> BuiltListRows {
    let mut out = Vec::new();
    let mut anchor_last_idx: Option<usize> = None;
    let mut selected_idx: Option<usize> = None;
    let reply_caret: std::cell::Cell<Option<(usize, u16)>> = std::cell::Cell::new(None);
    // One name lookup for the whole list, so a titled board resolves each path once.
    let names = crate::scope::ProjectNames::new(model.project_titles);
    // Every section heading has one blank list row above it. This row remains ordinary list
    // content, so selection scrolling keeps the section and its first task reachable.
    out.push(ListRow::Blank);

    // The peek weaves inline under its row in BOTH tiers: rows keep their tier styling,
    // the peek body is ordinary list content that scrolls with the section. The rail has
    // no peek: the task column already shows the task.
    let detail_target = if matches!(model.overlay, QueueOverlay::None) && !rail {
        model.detail_open
    } else {
        None
    };

    let build = RowBuild {
        model,
        geo,
        rail,
        names: &names,
        detail_target,
        reply_caret: &reply_caret,
        deferred,
        links,
        home: None,
    };
    let push_task = |id: Uuid,
                     out: &mut Vec<ListRow>,
                     selected_idx: &mut Option<usize>,
                     anchor_last_idx: &mut Option<usize>,
                     thread_label: bool,
                     dim: bool,
                     project_label: bool,
                     in_group: bool| {
        push_task_rows(
            &build,
            id,
            out,
            selected_idx,
            anchor_last_idx,
            RowFlags {
                thread_label,
                dim,
                project_label,
                in_group,
            },
        );
    };
    // A grouped section's (or the inbox's) sub-headers, each followed by its rows unless
    // folded.
    let push_groups = |section: &QueueSection,
                       out: &mut Vec<ListRow>,
                       selected_idx: &mut Option<usize>,
                       anchor_last_idx: &mut Option<usize>,
                       thread_label: bool,
                       project_label: bool| {
        for group in &section.groups {
            let folded = model.folded_groups.contains(&group.header_id);
            let header_selected = model.selection_id == Some(group.header_id);
            out.push(ListRow::GroupHeader {
                home: None,
                id: group.header_id,
                line: paint_group_header(
                    &group.label,
                    group.task_ids.len(),
                    geo.row_width,
                    header_selected,
                    folded,
                    true,
                ),
            });
            if header_selected {
                *selected_idx = Some(out.len() - 1);
            }
            if folded {
                continue;
            }
            for id in group.task_ids.iter().copied() {
                push_task(
                    id,
                    out,
                    selected_idx,
                    anchor_last_idx,
                    thread_label,
                    false,
                    project_label,
                    true,
                );
            }
        }
    };

    // The projects index paints navigation rows, not task sections. It is the one
    // surface whose rows are neither tasks nor chrome.
    if model.projects_index {
        out.push(ListRow::IndexHeader(paint_index_header(
            geo.row_width,
            model.env.any(),
        )));
        out.push(ListRow::Blank);
        if model.projects.is_empty() {
            out.push(ListRow::Hint(paint_bounded_line(
                "    no projects match",
                geo.row_width,
                style_dim(),
            )));
            return (out, anchor_last_idx, selected_idx, reply_caret.get());
        }
        for (index, _row) in model.projects.iter().enumerate() {
            let selected = index == model.projects_cursor;
            let envs = model.env.any();
            let (line, caret) =
                paint_project_row(model, &names, index, selected, geo.row_width, envs);
            out.push(ListRow::ProjectRow {
                home: None,
                index,
                line,
            });
            if selected {
                selected_idx = Some(out.len() - 1);
                if let Some(column) = caret {
                    reply_caret.set(Some((out.len() - 1, column)));
                }
            }
        }
        return (out, anchor_last_idx, selected_idx, reply_caret.get());
    }

    if model.view.sections.is_empty() && !model.search_query.trim().is_empty() {
        let message = format!("    no tasks match \"{}\"", model.search_query.trim());
        out.push(ListRow::Hint(paint_bounded_line(
            &message,
            geo.row_width,
            style_dim(),
        )));
        return (out, anchor_last_idx, selected_idx, reply_caret.get());
    }

    if let Some(summary) = model.summary.as_deref() {
        out.push(ListRow::Hint(paint_bounded_line(
            &format!("    {summary}"),
            geo.row_width,
            style_dim(),
        )));
    }

    for (section_idx, section) in model.view.sections.iter().enumerate() {
        // Inbox and archived paint their own selectable headers, dim rows under them.
        if section.kind == SectionKind::Archived {
            out.push(ListRow::Blank);
            out.push(ListRow::ArchivedHeader {
                line: paint_group_header(
                    "archived",
                    section.count,
                    geo.row_width,
                    model.archived_header_selected,
                    model.archived_collapsed,
                    true,
                ),
            });
            // The header pin must drive viewport follow exactly like a task row.
            if model.archived_header_selected {
                selected_idx = Some(out.len() - 1);
            }
            out.push(ListRow::Blank);
            if model.archived_collapsed {
                continue;
            }
            for id in section.task_ids.iter().copied() {
                // Archived rows paint dim but carry the same label as drawer rows.
                push_task(
                    id,
                    &mut out,
                    &mut selected_idx,
                    &mut anchor_last_idx,
                    true,
                    true,
                    model.show_project_meta,
                    false,
                );
            }
            continue;
        }
        if section.kind == SectionKind::Inbox {
            if !matches!(out.last(), Some(&ListRow::Blank)) {
                out.push(ListRow::Blank);
            }
            out.push(ListRow::InboxHeader {
                line: paint_group_header(
                    "inbox",
                    section.count,
                    geo.row_width,
                    model.inbox_header_selected,
                    model.inbox_collapsed,
                    false,
                ),
            });
            if model.inbox_header_selected {
                selected_idx = Some(out.len() - 1);
            }
            if model.inbox_collapsed {
                continue;
            }
            let grouped = !section.groups.is_empty();
            let thread_label =
                model.thread_labels && !(grouped && model.view.group == GroupBy::Thread);
            // Every desk inbox row is a desk task; its section already says so.
            let inbox_project_label = model.show_project_meta
                && model.surface != BoardSurface::Desk
                && !(grouped && model.view.group == GroupBy::Project);
            if grouped {
                push_groups(
                    section,
                    &mut out,
                    &mut selected_idx,
                    &mut anchor_last_idx,
                    thread_label,
                    inbox_project_label,
                );
                continue;
            }
            for id in section.task_ids.iter().copied() {
                push_task(
                    id,
                    &mut out,
                    &mut selected_idx,
                    &mut anchor_last_idx,
                    thread_label,
                    false,
                    inbox_project_label,
                    false,
                );
            }
            continue;
        }
        if !matches!(out.last(), Some(&ListRow::Blank)) {
            out.push(ListRow::Blank);
        }

        out.push(ListRow::Header(
            section.kind,
            section_idx,
            paint_section_header(section, geo.row_width, model.surface),
        ));
        out.push(ListRow::Blank);
        if section.empty_hint {
            let closed = model.nav.home.as_ref().is_some_and(|home| home.is_closed);
            out.push(ListRow::Hint(match closed {
                true => paint_closed_hint(geo.row_width),
                false => paint_empty_hint(geo.row_width),
            }));
            continue;
        }
        // Row labels omit whatever the surface, its filter, or its grouping already says
        // (the frame model's two dimension flags).
        // A section that actually groups drops its grouped dimension; ungrouped sections
        // (the done drawer) keep it.
        let grouped = !section.groups.is_empty();
        let thread_label = model.thread_labels && !(grouped && model.view.group == GroupBy::Thread);
        // `ON DECK · desk` already names its rows' scope.
        let section_project_label = model.show_project_meta
            && !(grouped && model.view.group == GroupBy::Project)
            && !(model.surface == BoardSurface::Desk && section.kind == SectionKind::OnDeck);
        if grouped {
            push_groups(
                section,
                &mut out,
                &mut selected_idx,
                &mut anchor_last_idx,
                thread_label,
                section_project_label,
            );
            continue;
        }
        for id in section.task_ids.iter().copied() {
            push_task(
                id,
                &mut out,
                &mut selected_idx,
                &mut anchor_last_idx,
                thread_label,
                false,
                section_project_label,
                false,
            );
        }
    }
    (out, anchor_last_idx, selected_idx, reply_caret.get())
}
