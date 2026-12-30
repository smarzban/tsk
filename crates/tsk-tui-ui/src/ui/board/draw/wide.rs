//! Wide-stage split board and Projects wide-board drawing.

use std::collections::BTreeSet;

use ratatui_core::terminal::Frame;

use crate::domain::HumanStatus;
use crate::ui::edit::escaped_line_window;
use crate::ui::render::{self, BoardSurface, QueueFrameModel, QueueOverlay};
use crate::ui::tier;

use super::super::model::{project_option_label, BoardInputMode, BoardModel, ProjectsView};
use super::cards_vm::row_reply_paint;
use super::verbs::{
    board_verb_items, editing_field, nav_paint, status_idle, status_reserve, status_row_content,
    task_header_state, wide_status_hint,
};
use super::{all_frame, board_surface, paint_board_form_toast, OverlayPayloads};

/// The wide stage slider: unboxed columns, one rule column, one shared footer.
///
/// Stage 0 is the board at full width, A splits board and task page, G puts the dim rail
/// beside the page, F is the page at full width. Focus follows the stage, and the footer
/// (rule, status row with its stage crumb, verb bar) is painted once across the frame.
pub(super) fn draw_wide_board(
    frame: &mut Frame,
    model: &BoardModel,
    area: ratatui_core::layout::Rect,
    responsive: tier::ResponsiveGeometry,
) -> render::QueueHitMap {
    if model.projects_overview()
        && matches!(
            model.wide_stage(),
            tier::WideStage::Split | tier::WideStage::Rail
        )
    {
        return draw_projects_wide_board(frame, model, area, responsive);
    }
    let stage = model.wide_stage();
    let task_focus = model.focused_surface() == tier::FocusedSurface::Task;
    let density = responsive.density;
    let queue_view = model.queue_view();
    let selection_id = model.chrome.saved_task.or(model.selection_id);
    let selected_task = selection_id.and_then(|id| model.snapshot.task(id));
    let surface = board_surface(model);
    let (status_owned, status_undo_offset, status_undo_width) = status_row_content(model);
    let verbs = board_verb_items(model);
    let payloads = OverlayPayloads::collect(model);
    let frame_geo = tier::resolve_density(area.width, area.height, density);
    let modal = payloads.modal(model, &frame_geo);

    // The footer's owner decides its rows: a bottom input, the palette query, or the verbs
    // of the focused surface. Column heights follow the footer's (possibly shifted) rule.
    let footer_needs_input = modal.as_ref().is_some_and(render::has_bottom_input)
        || (task_focus
            && matches!(
                model.input_mode(),
                BoardInputMode::EditThread | BoardInputMode::EditDue
            ));
    let mut board_frame = QueueFrameModel {
        all: None,
        tasks: model.snapshot.tasks(),
        project_titles: model.snapshot.project_titles(),
        project_title_edit: model
            .project_title_edit()
            .filter(|_| model.ui.project_picker().is_none())
            .map(|edit| (edit.buffer.value(), edit.buffer.cursor())),
        title_edit_path: model.project_title_edit().map(|edit| edit.path.as_str()),
        view: &queue_view,
        selection_id,
        marked_ids: model.marked_ids.clone(),
        nav: nav_paint(model),
        surface,
        thread_labels: model.row_label_dimensions().0,
        show_project_meta: model.row_label_dimensions().1,
        assignee_labels: model.assignee_label_shown(),
        messages_hidden: model.messages_hidden(),
        projects: &queue_view.projects,
        projects_index: surface == BoardSurface::Projects
            && matches!(model.projects_view(), ProjectsView::Overview),
        projects_cursor: model.projects_cursor(),
        search_query: model.search_query(),
        search_pinned: model.search_pinned(),
        summary: None,
        context: status_idle(model, surface, status_owned.is_some()),
        reserve_context: status_reserve(model, surface, status_owned.is_some()),
        has_update_notice: model.update_notice().is_some(),
        status_message: status_owned.as_deref(),
        status_undo_offset,
        status_undo_width,
        verb_items: &verbs,
        now: model.now(),
        overlay: if task_focus {
            QueueOverlay::None
        } else {
            modal.clone().unwrap_or(QueueOverlay::None)
        },
        detail_open: None,
        row_reply: row_reply_paint(model),
        list_scroll: model.list_scroll.get(),
        follow_list: model.follow_list.get(),
        archived_collapsed: model.archived_collapsed,
        archived_header_selected: model.archived_header_selected(),
        inbox_collapsed: model.inbox_collapsed,
        inbox_header_selected: model.inbox_header_selected(),
        rows_dim: model.focus_is_archived(),
        folded_groups: model.layout().folded.clone(),
        env: model.env_paint(),
    };
    let all = model.all_view();
    let all = all.map(|view| all_frame(model, view, &board_frame));
    board_frame.all = all.as_ref();
    let (footer_geo, context_extra) = render::with_context_rows(
        &board_frame,
        render::bottom_input_geometry(frame_geo, footer_needs_input),
        footer_needs_input,
    );
    let column_height = footer_geo.rule_row.unwrap_or(area.height);
    let column_geo = |width: u16| tier::resolve_column(width, column_height, area.height, density);
    let column_rect = |rect: ratatui_core::layout::Rect| {
        ratatui_core::layout::Rect::new(rect.x, rect.y, rect.width, column_height.min(rect.height))
    };

    let task_area = responsive.task_content();
    // The task column paints the retained page when it is bound to the selection (or owns
    // focus), otherwise a fresh view of the selected task, built only while the column is open:
    // a closed one paints none of it. Nothing here touches the model.
    let retained = model
        .form
        .as_ref()
        .filter(|form| form.is_task() && (task_focus || form.task_id() == selection_id));
    let preview_form = (!task_focus && retained.is_none() && task_area.width > 0)
        .then(|| selected_task.map(|task| model.preview_task_form(task)))
        .flatten();
    let task_form = retained.or(preview_form.as_ref());
    let task_geo = (task_area.width > 0).then(|| column_geo(task_area.width));
    let task_overlay = match (task_geo.as_ref(), task_form) {
        (Some(geo), Some(form)) => payloads.task_page(model, form, geo, true),
        (Some(_), None) => QueueOverlay::None,
        (None, _) => QueueOverlay::None,
    };
    let header_task = task_form.and_then(|form| {
        form.task_id()
            .and_then(|id| model.snapshot.task(id))
            .map(|task| (form, task))
    });
    let header_identifier = header_task.and_then(|(_, task)| task.board_identifier());
    // The page alone has no list beside it whose header would say whose board this is, and a list of all
    // Homes does not say it.
    let of_home = match model.is_on_all() {
        true => model.home_name(),
        false => model.home_chip().filter(|_| responsive.board.width == 0),
    };
    let header_state = header_task.map(|(form, task)| {
        let state = task_header_state(model, form, task);
        match &of_home {
            Some(home) => format!("{state} · {home}"),
            None => state,
        }
    });
    let editing_title = task_focus && model.input_mode() == BoardInputMode::EditTitle;
    let header_title: Option<(String, Option<u16>)> = header_task.map(|(form, task)| {
        if editing_title {
            let width = task_geo.map(|geo| geo.row_width as usize).unwrap_or(0);
            let glyph_w =
                render::display_width(render::task_status_glyph(task, model.snapshot.tasks()));
            let id_w = header_identifier
                .as_deref()
                .map(render::display_width)
                .unwrap_or(0);
            // The painted state slot keeps one trailing pad cell.
            let state_w = header_state
                .as_deref()
                .map(render::display_width)
                .unwrap_or(0)
                + 1;
            let room = render::task_header_title_room(width, glyph_w, id_w, state_w);
            let (text, cursor) = escaped_line_window(&form.title, room.max(1));
            (text, Some(cursor))
        } else {
            (form.title.value().to_string(), None)
        }
    });
    let header = header_title
        .as_ref()
        .map(|(title, cursor)| render::TaskColumnHeader {
            glyph: header_task
                .map(|(_, task)| render::task_status_glyph(task, model.snapshot.tasks()))
                .unwrap_or("○"),
            identifier: header_identifier.as_deref(),
            identifier_task: header_task.and_then(|(form, _)| form.task_id()),
            title,
            title_cursor_col: *cursor,
            state: header_state.as_deref().unwrap_or_default(),
            bold: task_focus,
        });

    let task_frame = QueueFrameModel {
        overlay: task_overlay.clone(),
        list_scroll: 0,
        follow_list: false,
        projects: &[],
        projects_index: false,
        ..board_frame.clone()
    };
    let footer_frame = QueueFrameModel {
        overlay: match (&modal, task_focus) {
            (Some(modal), _) => modal.clone(),
            (None, true) => task_overlay.clone(),
            (None, false) => QueueOverlay::None,
        },
        ..board_frame.clone()
    };

    let mut hits = render::QueueHitMap::default();
    let board_area = responsive.board;
    if board_area.width > 0 {
        let board_geo = column_geo(board_area.width);
        if stage == tier::WideStage::Rail {
            let rail_frame = QueueFrameModel {
                follow_list: true,
                ..board_frame.clone()
            };
            // The rail is never the focused column, so a drag copies nothing from it.
            let mut rail_hits =
                render::draw_rail_frame(frame, &rail_frame, &board_geo, column_rect(board_area));
            hits.regions.append(&mut rail_hits.regions);
        } else {
            let (mut board_hits, painted_list_scroll) =
                render::draw_queue_frame(frame, &board_frame, &board_geo, column_rect(board_area));
            hits.regions.append(&mut board_hits.regions);
            if !task_focus {
                hits.copyable.append(&mut board_hits.copyable);
                hits.scrolled = board_hits.scrolled;
            }
            hits.help_max_scroll = hits.help_max_scroll.or(board_hits.help_max_scroll);
            hits.cleanup_max_scroll = hits.cleanup_max_scroll.or(board_hits.cleanup_max_scroll);
            hits.cleanup_layout = hits
                .cleanup_layout
                .take()
                .or(board_hits.cleanup_layout.take());
            if let Some((scroll, max_scroll)) = painted_list_scroll {
                model.list_scroll.set(scroll);
                model.list_max_scroll.set(max_scroll);
            }
        }
    }
    if responsive.rule.width > 0 {
        let rule = column_rect(responsive.rule);
        let glyph = render::paint_bounded_line("│", 1, render::style_dim());
        let buf = frame.buffer_mut();
        for y in rule.top()..rule.bottom() {
            render::paint_line_in(
                buf,
                ratatui_core::layout::Rect::new(rule.x, y, 1, 1),
                &glyph,
            );
        }
    }
    if let Some(task_geo) = task_geo.as_ref() {
        let mut task_hits = render::draw_task_column(
            frame,
            &task_frame,
            task_geo,
            column_rect(task_area),
            header,
            modal.as_ref().filter(|_| task_focus),
        );
        // A board-owned preview keeps its control hits, but only the focus router reads
        // them: a click there moves the stage first, then dispatches against this frame.
        hits.regions.append(&mut task_hits.regions);
        if task_focus {
            hits.copyable.append(&mut task_hits.copyable);
            hits.scrolled = task_hits.scrolled;
        }
    }
    let (crumb, keys) = wide_status_hint(model);
    let mut footer_hits = render::draw_queue_footer(
        frame,
        &footer_frame,
        &footer_geo,
        area,
        Some(render::StatusHint { crumb, keys }),
        context_extra,
    );
    hits.regions.append(&mut footer_hits.regions);
    hits.copyable.append(&mut footer_hits.copyable);
    hits.footer = footer_hits.footer;
    paint_board_form_toast(frame, model, &footer_geo, area);
    hits
}

/// Draw the projects overview's two-stage preview. The left seat remains the index, while the
/// right seat is a nested project-board session whose footer becomes the shared footer in Rail.
pub(super) fn draw_projects_wide_board(
    frame: &mut Frame,
    model: &BoardModel,
    area: ratatui_core::layout::Rect,
    responsive: tier::ResponsiveGeometry,
) -> render::QueueHitMap {
    let stage = model.wide_stage();
    let density = responsive.density;
    let frame_geo = tier::resolve_density(area.width, area.height, density);
    let outer_view = model.queue_view();
    let outer_status = status_row_content(model);
    let outer_payloads = OverlayPayloads::collect(model);
    let outer_modal = if model.project_right_seat_focused() {
        None
    } else {
        outer_payloads.modal(model, &frame_geo)
    };

    let right = model.right_seat();
    let right_project_name = right.and_then(|right| {
        right
            .active_project()
            .map(|path| project_option_label(path, &right.project_names()))
            // Another Home may have one by that name.
            .map(
                |name| match model.home_name().filter(|_| model.is_on_all()) {
                    Some(home) => format!("{name} · {home}"),
                    None => name,
                },
            )
    });
    let right_view = right.map(BoardModel::queue_view);
    let right_payloads = right.map(OverlayPayloads::collect);
    let right_area = responsive.task_content();
    // Modal payloads only need the right seat's row width here. The final column height is
    // resolved below after the shared footer has reserved any bottom input rows.
    let right_modal_geo = tier::resolve_density(right_area.width, area.height, density);
    let right_modal = right.and_then(|right| {
        right_payloads
            .as_ref()
            .and_then(|payloads| payloads.modal(right, &right_modal_geo))
    });
    let right_focused = stage == tier::WideStage::Rail && right.is_some();
    let footer_needs_input = if right_focused {
        right_modal.as_ref().is_some_and(render::has_bottom_input)
            || right.is_some_and(|right| {
                matches!(
                    right.input_mode(),
                    BoardInputMode::EditThread | BoardInputMode::EditDue
                )
            })
    } else {
        outer_modal.as_ref().is_some_and(render::has_bottom_input)
    };
    let outer_verbs = board_verb_items(model);
    let mut outer_frame = QueueFrameModel {
        all: None,
        tasks: model.snapshot.tasks(),
        project_titles: model.snapshot.project_titles(),
        project_title_edit: model
            .project_title_edit()
            .filter(|_| model.ui.project_picker().is_none())
            .map(|edit| (edit.buffer.value(), edit.buffer.cursor())),
        title_edit_path: model.project_title_edit().map(|edit| edit.path.as_str()),
        view: &outer_view,
        selection_id: None,
        marked_ids: BTreeSet::new(),
        nav: nav_paint(model),
        surface: BoardSurface::Projects,
        thread_labels: false,
        show_project_meta: false,
        assignee_labels: true,
        messages_hidden: model.messages_hidden(),
        projects: &outer_view.projects,
        projects_index: true,
        projects_cursor: model.projects_cursor(),
        search_query: model.search_query(),
        search_pinned: model.search_pinned(),
        summary: None,
        context: status_idle(model, BoardSurface::Projects, outer_status.0.is_some()),
        reserve_context: status_reserve(model, BoardSurface::Projects, outer_status.0.is_some()),
        has_update_notice: model.update_notice().is_some(),
        status_message: outer_status.0.as_deref(),
        status_undo_offset: outer_status.1,
        status_undo_width: outer_status.2,
        verb_items: &outer_verbs,
        now: model.now(),
        overlay: outer_modal.clone().unwrap_or(QueueOverlay::None),
        detail_open: None,
        row_reply: None,
        list_scroll: model.list_scroll.get(),
        follow_list: model.follow_list.get(),
        archived_collapsed: model.archived_collapsed,
        archived_header_selected: false,
        inbox_collapsed: model.inbox_collapsed,
        inbox_header_selected: false,
        rows_dim: false,
        folded_groups: BTreeSet::new(),
        env: model.env_paint(),
    };

    // Reserved for the index whichever seat has the focus, so moving there resizes nothing.
    let all = model.all_view();
    let all = all.map(|view| all_frame(model, view, &outer_frame));
    outer_frame.all = all.as_ref();
    let (footer_geo, context_extra) = render::with_context_rows(
        &outer_frame,
        render::bottom_input_geometry(frame_geo, footer_needs_input),
        footer_needs_input,
    );
    let column_height = footer_geo.rule_row.unwrap_or(area.height);
    let column_geo = |width: u16| tier::resolve_column(width, column_height, area.height, density);
    let column_rect = |rect: ratatui_core::layout::Rect| {
        ratatui_core::layout::Rect::new(rect.x, rect.y, rect.width, column_height.min(rect.height))
    };

    let right_geo = (right_area.width > 0).then(|| column_geo(right_area.width));
    let right_status = right.map(status_row_content);
    let right_verbs = right.map(board_verb_items);
    let right_task_overlay = match (right, right_geo.as_ref(), right_payloads.as_ref()) {
        (Some(right), Some(geo), Some(payloads)) => right
            .form
            .as_ref()
            .filter(|form| {
                !(right.focused_surface() == tier::FocusedSurface::Board && form.is_task())
            })
            .map(|form| payloads.task_page(right, form, geo, true)),
        _ => None,
    };
    let right_overlay = right_modal.clone().or(right_task_overlay.clone());

    // A task page in the preview column uses the same two-row header as the ordinary wide task
    // column. The page payload deliberately omits that header when `column` is true, so build it
    // here before the shared footer is painted.
    let mut right_header_identifier = None;
    let mut right_header_title = String::new();
    let mut right_header_state = String::new();
    let mut right_header_glyph = "○";
    let mut right_header_task = None;
    let mut right_header_visible = false;
    let mut right_header_title_cursor = None;
    if let (Some(right), Some(geo), Some(_)) =
        (right, right_geo.as_ref(), right_task_overlay.as_ref())
    {
        if let Some(form) = right.form.as_ref() {
            if let Some(task_id) = form.task_id() {
                if let Some(task) = right.snapshot.task(task_id) {
                    right_header_visible = true;
                    right_header_task = Some(task.id);
                    right_header_glyph = render::task_status_glyph(task, right.snapshot.tasks());
                    right_header_identifier = task.board_identifier();
                    right_header_state = task_header_state(right, form, task);
                    if let Some(home) = model.home_name().filter(|_| model.is_on_all()) {
                        right_header_state.push_str(&format!(" · {home}"));
                    }
                }
            } else if !form.is_task() {
                // Expanded quick-add has no durable task to bind, but it still owns the right
                // column. Keep its draft title in the same header slot as a saved task instead
                // of letting draw_task_column replace it with the empty-pane hint.
                right_header_visible = true;
                right_header_glyph = render::status_glyph(HumanStatus::Ready);
                right_header_state = editing_field(right)
                    .map(|field| format!("editing {field}"))
                    .unwrap_or_else(|| "ready".to_string());
            }
            if right_header_visible {
                let width = geo.row_width as usize;
                let glyph_width = render::display_width(right_header_glyph);
                let identifier_width = right_header_identifier
                    .as_deref()
                    .map(render::display_width)
                    .unwrap_or(0);
                let state_width = render::display_width(&right_header_state) + 1;
                let room = render::task_header_title_room(
                    width,
                    glyph_width,
                    identifier_width,
                    state_width,
                );
                if right.input_mode() == BoardInputMode::EditTitle {
                    let (title, cursor) = escaped_line_window(&form.title, room.max(1));
                    right_header_title = title;
                    right_header_title_cursor = Some(cursor);
                } else {
                    right_header_title = form.title.value().to_string();
                }
            }
        }
    }
    let right_header = right_header_visible.then_some(render::TaskColumnHeader {
        glyph: right_header_glyph,
        identifier: right_header_identifier.as_deref(),
        identifier_task: right_header_task,
        title: &right_header_title,
        title_cursor_col: right_header_title_cursor,
        state: &right_header_state,
        bold: true,
    });

    let right_frame = right.and_then(|right| {
        let view = right_view.as_ref()?;
        let status = right_status.as_ref()?;
        let verbs = right_verbs.as_ref()?;
        Some(QueueFrameModel {
            all: None,
            tasks: right.snapshot.tasks(),
            project_titles: right.snapshot.project_titles(),
            project_title_edit: None,
            title_edit_path: None,
            view,
            selection_id: right.chrome.saved_task.or(right.selection_id),
            marked_ids: right.marked_ids.clone(),
            nav: nav_paint(right),
            surface: BoardSurface::Project,
            thread_labels: right.row_label_dimensions().0,
            show_project_meta: right.row_label_dimensions().1,
            assignee_labels: right.assignee_label_shown(),
            messages_hidden: right.messages_hidden(),
            projects: &[],
            projects_index: false,
            projects_cursor: 0,
            search_query: right.search_query(),
            search_pinned: right.search_pinned(),
            summary: None,
            context: status_idle(right, BoardSurface::Project, status.0.is_some()),
            reserve_context: status_reserve(right, BoardSurface::Project, status.0.is_some()),
            has_update_notice: right.update_notice().is_some(),
            status_message: status.0.as_deref(),
            status_undo_offset: status.1,
            status_undo_width: status.2,
            verb_items: verbs,
            now: model.now(),
            overlay: right_overlay.clone().unwrap_or(QueueOverlay::None),
            detail_open: (stage == tier::WideStage::Rail)
                .then_some(right.detail_open())
                .flatten(),
            row_reply: row_reply_paint(right),
            list_scroll: right.list_scroll.get(),
            follow_list: right.follow_list.get(),
            archived_collapsed: right.archived_collapsed,
            archived_header_selected: right.archived_header_selected(),
            inbox_collapsed: right.inbox_collapsed,
            inbox_header_selected: right.inbox_header_selected(),
            rows_dim: stage == tier::WideStage::Split || right.focus_is_archived(),
            folded_groups: right.layout().folded.clone(),
            env: right.env_paint(),
        })
    });
    let footer_frame = if right_focused {
        right_frame
            .as_ref()
            .expect("project rail has a right seat")
            .clone()
    } else {
        outer_frame.clone()
    };

    let mut hits = render::QueueHitMap::default();
    let board_area = responsive.board;
    if board_area.width > 0 {
        let board_geo = column_geo(board_area.width);
        let mut board_hits = if stage == tier::WideStage::Rail {
            render::draw_rail_frame(frame, &outer_frame, &board_geo, column_rect(board_area))
        } else {
            let (board_hits, painted_list_scroll) =
                render::draw_queue_frame(frame, &outer_frame, &board_geo, column_rect(board_area));
            if let Some((scroll, max_scroll)) = painted_list_scroll {
                model.list_scroll.set(scroll);
                model.list_max_scroll.set(max_scroll);
            }
            board_hits
        };
        hits.regions.append(&mut board_hits.regions);
        if !right_focused {
            hits.copyable.append(&mut board_hits.copyable);
            hits.scrolled = board_hits.scrolled;
        }
        hits.help_max_scroll = hits.help_max_scroll.or(board_hits.help_max_scroll);
        hits.cleanup_max_scroll = hits.cleanup_max_scroll.or(board_hits.cleanup_max_scroll);
        hits.cleanup_layout = hits
            .cleanup_layout
            .take()
            .or(board_hits.cleanup_layout.take());
    }
    if responsive.rule.width > 0 {
        let rule = column_rect(responsive.rule);
        let glyph = render::paint_bounded_line("│", 1, render::style_dim());
        let buf = frame.buffer_mut();
        for y in rule.top()..rule.bottom() {
            render::paint_line_in(
                buf,
                ratatui_core::layout::Rect::new(rule.x, y, 1, 1),
                &glyph,
            );
        }
    }
    if let (Some(right_frame), Some(right_geo)) = (right_frame.as_ref(), right_geo.as_ref()) {
        let (mut right_hits, painted_list_scroll) =
            if let Some(task_overlay) = right_task_overlay.as_ref() {
                let task_frame = QueueFrameModel {
                    overlay: task_overlay.clone(),
                    ..right_frame.clone()
                };
                (
                    render::draw_task_column(
                        frame,
                        &task_frame,
                        right_geo,
                        column_rect(right_area),
                        right_header,
                        right_modal.as_ref(),
                    ),
                    None,
                )
            } else if let Some(project_name) = right_project_name.as_deref() {
                render::draw_project_preview_frame(
                    frame,
                    right_frame,
                    right_geo,
                    column_rect(right_area),
                    project_name,
                    stage == tier::WideStage::Rail,
                )
            } else {
                render::draw_queue_frame_without_selector(
                    frame,
                    right_frame,
                    right_geo,
                    column_rect(right_area),
                )
            };
        hits.regions.append(&mut right_hits.regions);
        if right_focused {
            hits.copyable.append(&mut right_hits.copyable);
            hits.scrolled = right_hits.scrolled;
        }
        hits.help_max_scroll = hits.help_max_scroll.or(right_hits.help_max_scroll);
        hits.cleanup_max_scroll = hits.cleanup_max_scroll.or(right_hits.cleanup_max_scroll);
        hits.cleanup_layout = hits
            .cleanup_layout
            .take()
            .or(right_hits.cleanup_layout.clone());
        if let Some(right) = right {
            if let Some((scroll, max_scroll)) = painted_list_scroll {
                right.list_scroll.set(scroll);
                right.list_max_scroll.set(max_scroll);
            }
            if let Some(max_scroll) = right_hits.help_max_scroll {
                right.set_help_max_scroll(max_scroll);
            }
            if let Some(max_scroll) = right_hits.cleanup_max_scroll {
                right.cleanup_max_scroll.set(max_scroll);
            }
            if let Some(layout) = &right_hits.cleanup_layout {
                right.cleanup_layout.replace(layout.clone());
            }
        }
    }

    let (crumb, keys) = wide_status_hint(model);
    let mut footer_hits = render::draw_queue_footer(
        frame,
        &footer_frame,
        &footer_geo,
        area,
        Some(render::StatusHint { crumb, keys }),
        context_extra,
    );
    hits.regions.append(&mut footer_hits.regions);
    hits.copyable.append(&mut footer_hits.copyable);
    hits.footer = footer_hits.footer;
    hits
}
