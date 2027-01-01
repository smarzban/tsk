//! Queue chrome, overlays, verb bar, and frame drawing hooks.

mod cards_vm;
mod task_page_rows;
mod task_page_vm;
mod verbs;
mod wide;

use std::path::Path;

use ratatui_core::terminal::Frame;

use crate::domain::TaskScope;
use crate::ui::capture::CaptureField;
use crate::ui::edit::{escaped_line_window, wrapped_edit_rows, EditBuffer};
use crate::ui::input::{help_card_lines_shared, HelpFor};
use crate::ui::mouse::BoardPopup;
use crate::ui::present_line;
use crate::ui::render::{
    self, BoardSurface, FormDropdown, PaletteCommandRow, QueueFrameModel, QueueOverlay,
};
use crate::ui::tier;

use super::commands::CommandSurface;
use super::model::{
    project_option_label, AllHome, AllView, BoardForm, BoardInputMode, BoardModel, PickerTab,
    ProjectsView,
};

use self::cards_vm::{
    block_card_overlay, home_dir, launch_overlay, row_reply_paint, sync_overlay, typed_overlay,
};
pub(crate) use self::cards_vm::{cleanup_overlay, cleanup_run_overlay, dispatch_overlay};
use self::task_page_vm::build_task_page_overlay;
pub use self::verbs::board_verb_items;
use self::verbs::{nav_paint, status_idle, status_reserve, status_row_content};
use self::wide::draw_wide_board;

/// Which surface the list paints, from the destination and its View control.
pub(super) fn board_surface(model: &BoardModel) -> BoardSurface {
    match model.effective_lens() {
        crate::ui::queue::BoardLens::Desk => BoardSurface::Desk,
        crate::ui::queue::BoardLens::Projects => BoardSurface::Projects,
        crate::ui::queue::BoardLens::ThreadView(_)
        | crate::ui::queue::BoardLens::AssigneeView(_) => BoardSurface::ThreadView,
        crate::ui::queue::BoardLens::Project(_)
        | crate::ui::queue::BoardLens::ArchivedProject(_) => BoardSurface::Project,
    }
}

/// Draw the board into any ratatui frame (live TTY or [`ratatui_core::backend::TestBackend`]).
///
/// the paints the queue frame via [`render::draw_queue_frame`]. Classic master-detail
/// chrome is retired; overlays that still need the classic layout (edit band, save
/// recovery banner via message) are layered lightly on top where session mode requires it.
pub fn draw_board(frame: &mut Frame, model: &BoardModel) -> render::QueueHitMap {
    let hits = draw_board_impl(frame, model);
    if let Some(selection) = model.selection_on(&hits) {
        crate::ui::text_select::paint_selection(frame, &selection, &hits.copyable);
    }
    hits
}

/// The mouse hit-map for one board frame, without a live terminal.
///
/// [`draw_board`] is the one painter every board size uses; this renders the identical
/// frame into a scratch buffer purely to recover the hit-map [`draw_board_impl`] builds
/// beside the paint, so the live mouse loop and the screen the user is looking at can
/// never disagree about where a control is -- there is no second, hand-maintained copy of
/// the geometry to drift out of step with a renderer change.
pub fn board_hit_map(area: ratatui_core::layout::Rect, model: &BoardModel) -> render::QueueHitMap {
    #[cfg(any(test, feature = "test-support"))]
    SCRATCH_HIT_MAPS.with(|count| count.set(count.get() + 1));
    scratch_hit_map(area, model)
}

#[cfg(any(test, feature = "test-support"))]
thread_local! {
    static SCRATCH_HIT_MAPS: std::cell::Cell<u64> = const { std::cell::Cell::new(0) };
}

/// How many scratch paints [`board_hit_map`] has run on this thread.
#[cfg(any(test, feature = "test-support"))]
pub fn scratch_hit_maps() -> u64 {
    SCRATCH_HIT_MAPS.with(std::cell::Cell::get)
}

/// [`board_hit_map`]'s scratch paint, uncounted: what a reused hit map is checked against.
pub fn scratch_hit_map(
    area: ratatui_core::layout::Rect,
    model: &BoardModel,
) -> render::QueueHitMap {
    use ratatui_core::backend::TestBackend;
    use ratatui_core::terminal::Terminal;

    let width = area.width.max(1);
    let height = area.height.max(1);
    let mut terminal = Terminal::new(TestBackend::new(width, height)).expect("scratch terminal");
    let mut hits = render::QueueHitMap::default();
    let _ = terminal.draw(|frame| {
        hits = draw_board_impl(frame, model);
    });
    hits
}

/// Board-level surfaces whose payloads must outlive the overlay borrowing them.
pub(super) struct OverlayPayloads {
    help_lines: std::sync::Arc<[String]>,
    palette_commands: Vec<PaletteCommandRow>,
    scope_options: Vec<String>,
    list_picker_options: Vec<String>,
    list_picker_query: Option<String>,
    list_picker_selected: usize,
    scope_tabs: Option<render::PickerTabsPaint>,
    scope_selected: usize,
}

impl OverlayPayloads {
    pub(super) fn collect(model: &BoardModel) -> Self {
        let help_lines = if model.input_mode() == BoardInputMode::Help {
            help_card_lines_shared(
                model.help_query(),
                HelpFor {
                    environments: model.env_choice(&[]),
                    homes: model.has_several_homes(),
                },
            )
        } else {
            std::sync::Arc::from([])
        };
        let palette_commands: Vec<PaletteCommandRow> =
            if model.command_surface() == CommandSurface::Palette {
                let visible = model.visible_commands();
                let selected = model.command_selected();
                visible
                    .iter()
                    .enumerate()
                    .map(|(i, cmd)| PaletteCommandRow {
                        label: cmd.label.clone(),
                        selected: Some(i) == selected,
                    })
                    .collect()
            } else {
                Vec::new()
            };
        let scope_options: Vec<String> = if model.popup() == BoardPopup::ProjectPicker {
            model.project_picker_labels()
        } else if model.input_mode() == BoardInputMode::FormDropdown {
            match model.form.as_ref().map(|form| form.focus) {
                Some(CaptureField::Scope) => model
                    .form_scope_options()
                    .iter()
                    .map(|scope| match scope {
                        TaskScope::Global => "desk".to_string(),
                        TaskScope::Project { path } => model.project_name(Path::new(path)),
                    })
                    .collect(),
                Some(CaptureField::Assignee) => model
                    .form
                    .as_ref()
                    .map(|form| {
                        form.assignee_options
                            .iter()
                            .map(|option| match option {
                                Some(assignee) if assignee.is_person() => {
                                    crate::domain::display_name(&assignee.name)
                                }
                                Some(assignee) => assignee.name.clone(),
                                None => "none".to_string(),
                            })
                            .collect()
                    })
                    .unwrap_or_default(),
                Some(CaptureField::Base) | None => Vec::new(),
                _ => Vec::new(),
            }
        } else {
            Vec::new()
        };
        let active = model.list_picker_active();
        let list_picker_options = model
            .visible_list_picker_options()
            .into_iter()
            .map(|(index, option)| {
                if option.value == super::model::ListPickerValue::Unavailable {
                    format!("({})", option.label)
                } else {
                    let mut row = match option.count {
                        Some(count) => format!("{}  {count}", option.label),
                        None => option.label,
                    };
                    if let super::model::ListPickerValue::Home(slot) = option.value {
                        row.push_str(&model.home_standing(slot));
                    }
                    // The tabbed filter pickers mark the choice the board applies.
                    if active == Some(index) {
                        row.push_str("  \u{2713}");
                    }
                    row
                }
            })
            .collect();
        let list_picker_query = model.list_picker_query().map(str::to_string);
        let list_picker_selected = model.list_picker_selected();
        let scope_selected = if model.popup() == BoardPopup::ProjectPicker {
            model.project_picker_index().unwrap_or(0)
        } else {
            model
                .form
                .as_ref()
                .map(|form| match form.focus {
                    CaptureField::Scope => form.scope_selected,
                    CaptureField::Assignee => form.assignee_selected,
                    CaptureField::Base => 0,
                    _ => 0,
                })
                .unwrap_or(0)
        };
        let scope_tabs = model
            .picker_tab()
            .map(|tab| render::PickerTabsPaint::Project {
                archived_active: tab == PickerTab::Archived,
                archived_count: model
                    .ui
                    .project_picker()
                    .map_or(0, |picker| picker.archived.len()),
                sort: model.project_sort().label(),
            });
        Self {
            help_lines,
            palette_commands,
            scope_options,
            list_picker_options,
            list_picker_query,
            list_picker_selected,
            scope_selected,
            scope_tabs,
        }
    }

    /// The board-level modal or capture surface that outranks the list and the page, if any.
    pub(super) fn modal<'a>(
        &'a self,
        model: &'a BoardModel,
        geo: &tier::TierGeometry,
    ) -> Option<QueueOverlay<'a>> {
        if model.input_mode() == BoardInputMode::Search {
            let input_width = (geo.row_width as usize).saturating_sub(2);
            let query = EditBuffer::new(model.search_query(), model.search_query().chars().count());
            let (text, cursor_col) = escaped_line_window(&query, input_width);
            return Some(QueueOverlay::Search {
                input: crate::ui::render::BottomInputSlot {
                    text,
                    cursor_col,
                    placeholder: if model.projects_overview() {
                        "search projects…"
                    } else {
                        "search tasks…"
                    },
                    refusal: None,
                    message: model.message(),
                    above_rows: Vec::new(),
                    cursor_row_offset: 0,
                },
            });
        }
        if let Some(quick_add) = model.quick_add.as_ref().filter(|_| {
            matches!(
                model.input_mode(),
                BoardInputMode::QuickAdd | BoardInputMode::SaveRecovery
            )
        }) {
            let input_width = (geo.row_width as usize).saturating_sub(2);
            // A long title wraps instead of scrolling sideways. Exactly ONE row above
            // the input is reserved (the message row: the shifted rule sits two up),
            // so the draft may span at most two painted rows, windowed by the
            // minimum that keeps the caret's wrapped row visible. Longer drafts
            // window vertically rather than touching chrome.
            const QUICK_ADD_MAX_ROWS: usize = 2;
            let (all_rows, cursor_row, cursor_column) =
                wrapped_edit_rows(&quick_add.title, input_width);
            let shown = all_rows.len().clamp(1, QUICK_ADD_MAX_ROWS);
            let start = cursor_row
                .min(all_rows.len().saturating_sub(1))
                .saturating_sub(shown - 1);
            let window: Vec<String> = all_rows[start..(start + shown).min(all_rows.len())].to_vec();
            let caret_index = cursor_row.saturating_sub(start);
            let title = window.last().cloned().unwrap_or_default();
            // Continuations paint top-first (the painter stacks them upward by index).
            let above_rows: Vec<String> = window[..window.len().saturating_sub(1)].to_vec();
            let multiline = window.len() > 1;
            // The row names its destination so Enter never has to move the user's
            // view to prove where the task went.
            let destination = match &quick_add.scope {
                TaskScope::Project { path } => {
                    project_option_label(Path::new(path), &model.project_names())
                }
                TaskScope::Global => "desk".to_string(),
            };
            // On the list of all Homes it says whose that is.
            let destination = match model.home_name().filter(|_| model.is_on_all()) {
                Some(home) => format!("{home} · {destination}"),
                None => destination,
            };
            let destination = match model.env_hint(&quick_add.scope, quick_add.env.as_ref()) {
                Some(env) => format!("{destination} · {env}"),
                None => destination,
            };
            return Some(QueueOverlay::QuickAdd {
                input: crate::ui::render::BottomInputSlot {
                    text: title,
                    cursor_col: u16::try_from(cursor_column).unwrap_or(u16::MAX),
                    placeholder: if model.env_choice(&[]) {
                        "title…   !p project · !t thread · !a assignee · !e environment · !b base · !d due"
                    } else {
                        "title…   !p project · !t thread · !a assignee · !b base · !d due"
                    },
                    refusal: None,
                    // Save recovery owns the verb row; ordinary quick-add refusals
                    // use the shared slot's reserved row above the cursor. A wrapped
                    // draft owns those rows itself, so the message yields while it is
                    // up and returns when the draft is back under the cap.
                    message: (!multiline && model.input_mode() != BoardInputMode::SaveRecovery)
                        .then(|| model.message())
                        .flatten(),
                    above_rows,
                    cursor_row_offset: u16::try_from(
                        window.len().saturating_sub(1).saturating_sub(caret_index),
                    )
                    .unwrap_or(0),
                },
                destination,
                recovery: model.input_mode() == BoardInputMode::SaveRecovery,
                completion: model
                    .quick_add_completion()
                    .filter(|_| model.input_mode() == BoardInputMode::QuickAdd)
                    .map(|open| crate::ui::render::CompletionPaint {
                        rows: &open.rows,
                        selected: open.selected,
                        line_offset: &open.line_offset,
                        max_line_offset: &open.max_line_offset,
                        x: u16::try_from(
                            (cursor_column + 2).saturating_sub(model.completion_word_width()),
                        )
                        .unwrap_or(u16::MAX),
                    }),
            });
        }
        if model.input_mode() == BoardInputMode::Help {
            return Some(QueueOverlay::Help {
                query: model.help_query(),
                lines: &self.help_lines,
                scroll: model.help_scroll(),
            });
        }
        if model.command_surface() == CommandSurface::Palette {
            return Some(QueueOverlay::Palette {
                query: model.command_query(),
                commands: &self.palette_commands,
            });
        }
        if let Some(prompt) = model.cleanup_prompt() {
            return Some(match model.cleanup_run() {
                Some(run) => cleanup_run_overlay(prompt, &run),
                None => cleanup_overlay(prompt, home_dir().as_deref()),
            });
        }
        if let Some(card) = model.block_card() {
            return Some(block_card_overlay(model, card));
        }
        if let Some(prompt) = model.dispatch_prompt() {
            return Some(dispatch_overlay(
                prompt,
                |launch| model.default_branch_of(launch),
                |target| model.card_env(target),
            ));
        }
        if let Some(prompt) = model.launch_card() {
            return Some(launch_overlay(prompt));
        }
        if let Some(prompt) = model.sync_card() {
            return Some(sync_overlay(prompt));
        }
        if let Some(card) = model.typed_card() {
            return Some(typed_overlay(card));
        }
        if model.input_mode() == BoardInputMode::ListPicker {
            if let Some(title) = model.after_picker_title() {
                return Some(QueueOverlay::AfterPicker(render::AfterPickerPaint {
                    title,
                    query: self.list_picker_query.as_deref().unwrap_or(""),
                    rows: &self.list_picker_options,
                    pinned_rows: model.after_picker_pinned_rows(),
                    selected: self.list_picker_selected,
                }));
            }
            let title = match model.list_picker_kind() {
                Some(crate::ui::board::ListPickerKind::ProjectsView) => "view",
                Some(crate::ui::board::ListPickerKind::Assignee) => "assignee",
                Some(crate::ui::board::ListPickerKind::WaitingOn) => "waiting on",
                Some(crate::ui::board::ListPickerKind::Base) => "base",
                Some(crate::ui::board::ListPickerKind::Checkout) => "checkout",
                Some(crate::ui::board::ListPickerKind::Env) => "run on",
                Some(crate::ui::board::ListPickerKind::GroupBy) => "group by",
                Some(crate::ui::board::ListPickerKind::SortBy) => "sort by",
                Some(crate::ui::board::ListPickerKind::Home) => "Home",
                Some(crate::ui::board::ListPickerKind::AddTo) => "add to",
                _ => "filter",
            };
            return Some(QueueOverlay::ScopeDropdown {
                options: &self.list_picker_options,
                selected: self
                    .list_picker_selected
                    .min(self.list_picker_options.len().saturating_sub(1)),
                tabs: model
                    .list_picker_tab()
                    .map(|active| render::PickerTabsPaint::Filter {
                        tabs: model.list_picker_tabs(),
                        active,
                    }),
                title: Some(title),
                query: self.list_picker_query.as_deref(),
                removable: model.assignee_picker_person().is_some(),
                editing: None,
            });
        }
        if model.popup() == BoardPopup::ProjectPicker {
            return Some(QueueOverlay::ScopeDropdown {
                options: &self.scope_options,
                selected: self.scope_selected,
                tabs: self.scope_tabs,
                title: None,
                query: None,
                removable: false,
                editing: model
                    .project_title_edit()
                    .map(|edit| (edit.buffer.value(), edit.buffer.cursor())),
            });
        }
        None
    }

    /// The open task page, painted from the retained form at `geo`.
    pub(super) fn task_page<'a>(
        &'a self,
        model: &'a BoardModel,
        form: &'a BoardForm,
        geo: &tier::TierGeometry,
        column: bool,
    ) -> QueueOverlay<'a> {
        let scope_dropdown =
            (model.input_mode() == BoardInputMode::FormDropdown).then_some(FormDropdown {
                options: &self.scope_options,
                selected: self.scope_selected,
                field: form.focus,
                anchor_x: 0,
            });
        build_task_page_overlay(model, form, geo, scope_dropdown, column)
    }
}

/// The list of all Homes over `base`, which is the frame of the board with the cursor. That is on no other
/// one, and what those have marked, folded and called is their own.
pub(super) fn all_frame<'a>(
    model: &BoardModel,
    view: &'a AllView,
    base: &QueueFrameModel<'a>,
) -> render::AllFrame<'a> {
    let own = model.own_slot();
    let mut nothing_open = base.clone();
    nothing_open.overlay = QueueOverlay::None;
    let frame = |home: &'a AllHome| render::HomeFrame {
        home: home.slot,
        name: &home.name,
        owner: home.owner.clone(),
        frame: match home.slot == own {
            true => nothing_open.clone(),
            false => QueueFrameModel {
                tasks: home.snapshot.tasks(),
                project_titles: home.snapshot.project_titles(),
                view: &home.view,
                projects: &home.view.projects,
                // None of them.
                projects_cursor: usize::MAX,
                project_title_edit: None,
                title_edit_path: None,
                selection_id: None,
                marked_ids: home.marked.clone(),
                detail_open: None,
                row_reply: None,
                folded_groups: home.folded.clone(),
                env: crate::ui::envs::EnvPaint {
                    placement: Some(home.snapshot.placement()),
                    links: home.links.clone(),
                    picked: None,
                },
                ..nothing_open.clone()
            },
        },
    };
    render::AllFrame {
        homes: view.homes().iter().map(frame).collect(),
        queue: view.queue(),
        own,
        standing: model.homes_standing(),
    }
}

fn draw_board_impl(frame: &mut Frame, model: &BoardModel) -> render::QueueHitMap {
    let hits = draw_board_hits(frame, model);
    // Renderer-recorded horizon for the help card, like the list's max scroll: the reducer
    // clamps with it so the offset never runs past the last page.
    if let Some(max_scroll) = hits.help_max_scroll {
        model.set_help_max_scroll(max_scroll);
    }
    if let Some(max_scroll) = hits.cleanup_max_scroll {
        model.cleanup_max_scroll.set(max_scroll);
    }
    if let Some(layout) = &hits.cleanup_layout {
        model.cleanup_layout.replace(layout.clone());
    }
    hits
}

fn draw_board_hits(frame: &mut Frame, model: &BoardModel) -> render::QueueHitMap {
    let area = frame.area();
    // A capture draft (quick-add expanded with Tab) owns the whole frame at every width; the
    // wide task column paints task forms only. `responsive_geometry` folds that rule in.
    let responsive = model.responsive_geometry(area);
    if responsive.presentation == tier::ResponsivePresentation::WideSplit {
        return draw_wide_board(frame, model, area, responsive);
    }
    let geo = tier::resolve(area.width, area.height);
    let queue_view = model.queue_view();
    let selection_id = model.chrome.saved_task.or(model.selection_id);
    let surface = board_surface(model);
    let (status_owned, status_undo_offset, status_undo_width) = status_row_content(model);
    // The verb bar entries: computed from the selection and the open surface so the label
    // is true for the row it describes, and drawn from this one function -- the same one
    // the goldens call -- so a later edit to either side cannot silently re-open wording
    // drift.
    let verbs = board_verb_items(model);
    let payloads = OverlayPayloads::collect(model);
    let overlay = match payloads.modal(model, &geo) {
        Some(modal) => modal,
        None => match model.form.as_ref() {
            // A parked task page is not painted while the board owns the frame.
            Some(form)
                if !(model.focused_surface() == tier::FocusedSurface::Board && form.is_task()) =>
            {
                payloads.task_page(model, form, &geo, false)
            }
            _ => QueueOverlay::None,
        },
    };
    let mut frame_model = QueueFrameModel {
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
        overlay,
        detail_open: model.detail_open,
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
    let all = all.map(|view| all_frame(model, view, &frame_model));
    frame_model.all = all.as_ref();
    let (hits, painted_list_scroll) = render::draw_queue_frame(frame, &frame_model, &geo, area);
    if let Some((scroll, max_scroll)) = painted_list_scroll {
        model.list_scroll.set(scroll);
        model.list_max_scroll.set(max_scroll);
    }
    paint_board_form_toast(frame, model, &geo, area);
    hits
}

/// Board-form edits use the task page's status and verb rows rather than an inline rule row.
pub(super) fn paint_board_form_toast(
    frame: &mut Frame,
    model: &BoardModel,
    geo: &tier::TierGeometry,
    area: ratatui_core::layout::Rect,
) {
    if model.open_field_edit().is_some() && model.form.is_none() {
        if let Some(row) = geo.rule_row {
            let toast_area =
                ratatui_core::layout::Rect::new(area.x, area.y.saturating_add(row), area.width, 1);
            // Use the mono-only helpers so no product frame emits foreground or background
            // color SGR codes.
            render::paint_paragraph(
                frame.buffer_mut(),
                toast_area,
                present_line(
                    &model.edit_chrome_row(toast_area.width as usize),
                    toast_area.width as usize,
                ),
                render::style_bold(),
            );
        }
    }
}
