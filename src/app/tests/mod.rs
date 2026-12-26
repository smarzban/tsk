mod bulk_cleanup;
mod capture_steps;
mod keyboard_paste;
mod merge_cleanup;
mod projects_preview;
mod projects_view;
mod queued_cleanup;
mod quick_assign;
mod remote_board;
mod revalidation;
mod routing;
mod save_recovery;
mod terminal_session;

use std::env;
use std::io;
use std::path::{Path, PathBuf};

use crossterm::event::{
    Event, KeyCode, KeyEvent, KeyEventKind, KeyModifiers, MouseButton, MouseEvent, MouseEventKind,
};
use ratatui_core::backend::TestBackend;
use ratatui_core::layout::{Position, Rect};
use ratatui_core::style::Modifier;
use ratatui_core::terminal::Terminal;

use crate::app::bootstrap::{quick_capture_finished, seed_quick_capture};
use crate::app::cleanup::{offer_cleanup_prompt_with_host, CleanupOffer, CLEANUP_BUSY};
use crate::app::orchestrator::handle_board_intent;
use crate::app::persistence::{
    apply_board_intent_presenting_rejection, apply_board_intent_with_save_recovery,
    board_rejection_message, BoardSaveContext,
};
use crate::app::routing::mouse::{
    board_mouse_click_intent_after_focus, board_mouse_intent, board_scrollbar_mouse_route,
    mouse_intent_target, mouse_intent_target_mut, press_survives_off_focus, ReflowRowClick,
};
use crate::app::routing::{
    auto_open_projects_preview, board_input_mode_for_area, board_intent_for_area,
    board_intent_for_presentation, board_intent_target_mut, board_key_intent,
    board_keyboard_intent, board_keyboard_intent_for_area, board_paste_intent, board_takes_key,
    dispatch_board_intent, resolve_board_surface, route_board_intent, sync_focused_project_preview,
    BoardDispatchRoute, BoardIntentTarget, RoutedBoardIntent,
};
use crate::app::runtime::{board_background_step, board_idle_tick, FramePoll};
use crate::app::selection_drag::copy_task_number_with;
use crate::app::terminal::{is_redraw_request, redraw_on_request, sync_frame_presentation};
use crate::app::{resolve_mode_from, AppMode};
use crate::context::InvocationSnapshot;
use crate::domain::{DomainError, DomainState, HumanStatus, ProvenanceOrigin, TaskScope};
use crate::save_recovery::SaveRecovery;
use crate::store::TaskStore;
use crate::ui::board::{
    apply_intent, board_hit_map, board_intent_may_persist, draw_board, resolve_board_command,
    BoardInputMode, BoardModel, CleanupRow, CommandSurface, IntentOutcome,
};
use crate::ui::capture::{
    apply_capture_intent, CaptureField, CaptureModel, TITLE_REQUIRED_MESSAGE,
};
use crate::ui::input::{map_capture_paste_state, map_key, BoardIntent, CaptureIntent};
use crate::ui::mouse::{
    focused_mouse_area, left_click, map_board_mouse, map_responsive_board_mouse,
    press_on_focused_surface, wide_mouse_focus_intent, ScrollbarMouse,
};
use crate::ui::queue::NavTab;

pub(super) static TEMP_DIR_SEQ: std::sync::atomic::AtomicUsize =
    std::sync::atomic::AtomicUsize::new(0);

pub(super) fn board_fixture(title: &str, notes: Option<String>) -> (DomainState, BoardModel) {
    let mut domain = DomainState::new();
    domain
        .create(
            title,
            notes,
            TaskScope::Global,
            ProvenanceOrigin::Manual,
            None,
        )
        .expect("create board fixture");
    let model = BoardModel::from_domain(&domain, None);
    (domain, model)
}

pub(super) fn click_at(area: Rect) -> MouseEvent {
    MouseEvent {
        kind: MouseEventKind::Down(MouseButton::Left),
        column: area.x,
        row: area.y,
        modifiers: KeyModifiers::NONE,
    }
}

pub(super) fn stage_right(domain: &mut DomainState, model: &mut BoardModel, times: usize) {
    for _ in 0..times {
        apply_intent(domain, model, BoardIntent::StageRight, None).expect("stage right");
    }
}

pub(super) fn projects_preview_fixture() -> (DomainState, BoardModel, uuid::Uuid) {
    let mut domain = DomainState::new();
    let id = domain
        .create(
            "preview task",
            Some("preview notes".into()),
            TaskScope::Project {
                path: "/repos/preview".into(),
            },
            ProvenanceOrigin::Manual,
            None,
        )
        .expect("create preview task");
    let mut model = BoardModel::from_domain(&domain, None);
    apply_intent(
        &mut domain,
        &mut model,
        BoardIntent::SelectNavTab(NavTab::Projects),
        None,
    )
    .expect("open projects overview");
    stage_right(&mut domain, &mut model, 2);
    (domain, model, id)
}

pub(super) fn projects_preview_open_tasks_fixture() -> (DomainState, BoardModel) {
    let mut domain = DomainState::new();
    for title in ["first open task", "second open task"] {
        domain
            .create(
                title,
                None,
                TaskScope::Project {
                    path: "/repos/preview".into(),
                },
                ProvenanceOrigin::Manual,
                None,
            )
            .expect("create open preview task");
    }
    let mut model = BoardModel::from_domain(&domain, None);
    apply_intent(
        &mut domain,
        &mut model,
        BoardIntent::SelectNavTab(NavTab::Projects),
        None,
    )
    .expect("open projects overview");
    stage_right(&mut domain, &mut model, 2);
    (domain, model)
}

pub(super) fn selected_row(model: &BoardModel) -> Option<uuid::Uuid> {
    model
        .selected_index()
        .and_then(|index| model.visible_ids().get(index).copied())
}

pub(super) fn preview_key_intent(model: &mut BoardModel, area: Rect, key: KeyEvent) -> BoardIntent {
    let mode = resolve_board_surface(area, model);
    let right = model.right_seat().expect("projects rail has a right seat");
    board_keyboard_intent_for_area(right, area, mode, key).expect("preview key intent")
}

pub(super) fn projects_overview_fixture() -> (DomainState, BoardModel) {
    let mut domain = DomainState::new();
    domain
        .create(
            "alpha task",
            None,
            TaskScope::Project {
                path: "/repos/alpha".into(),
            },
            ProvenanceOrigin::Manual,
            None,
        )
        .expect("create alpha task");
    domain
        .create(
            "beta task",
            None,
            TaskScope::Project {
                path: "/repos/beta".into(),
            },
            ProvenanceOrigin::Manual,
            None,
        )
        .expect("create beta task");
    let mut model = BoardModel::from_domain(&domain, None);
    apply_intent(
        &mut domain,
        &mut model,
        BoardIntent::SelectNavTab(NavTab::Projects),
        None,
    )
    .expect("open projects overview");
    (domain, model)
}

/// A terminal that never answers the cursor position query, like a host that drops
/// the request; everything else is a [`TestBackend`].
pub(super) struct NoCursorReplyBackend(pub(super) TestBackend);

impl ratatui_core::backend::Backend for NoCursorReplyBackend {
    type Error = io::Error;

    fn draw<'a, I>(&mut self, content: I) -> io::Result<()>
    where
        I: Iterator<Item = (u16, u16, &'a ratatui_core::buffer::Cell)>,
    {
        self.0.draw(content).map_err(|never| match never {})
    }
    fn hide_cursor(&mut self) -> io::Result<()> {
        self.0.hide_cursor().map_err(|never| match never {})
    }
    fn show_cursor(&mut self) -> io::Result<()> {
        self.0.show_cursor().map_err(|never| match never {})
    }
    fn get_cursor_position(&mut self) -> io::Result<ratatui_core::layout::Position> {
        Err(io::Error::other("cursor position query unanswered"))
    }
    fn set_cursor_position<P: Into<ratatui_core::layout::Position>>(
        &mut self,
        position: P,
    ) -> io::Result<()> {
        self.0
            .set_cursor_position(position)
            .map_err(|never| match never {})
    }
    fn clear(&mut self) -> io::Result<()> {
        self.0.clear().map_err(|never| match never {})
    }
    fn clear_region(&mut self, clear_type: ratatui_core::backend::ClearType) -> io::Result<()> {
        self.0
            .clear_region(clear_type)
            .map_err(|never| match never {})
    }
    fn size(&self) -> io::Result<ratatui_core::layout::Size> {
        self.0.size().map_err(|never| match never {})
    }
    fn window_size(&mut self) -> io::Result<ratatui_core::backend::WindowSize> {
        self.0.window_size().map_err(|never| match never {})
    }
    fn flush(&mut self) -> io::Result<()> {
        ratatui_core::backend::Backend::flush(&mut self.0).map_err(|never| match never {})
    }
}

pub(super) fn grouped_header_fixture(scope: TaskScope) -> (DomainState, BoardModel, uuid::Uuid) {
    let mut domain = DomainState::new();
    let mut row = None;
    // The loose task leads (hottest group first) and its title wraps in the narrow
    // Split preview but not in Rail, so the slide moves the `#ship` sub-header.
    for (title, thread) in [
        ("shipping task", Some("ship")),
        (
            "loose task whose title runs long enough to wrap only in the split preview",
            None,
        ),
    ] {
        let id = domain
            .create(
                title,
                None,
                scope.clone(),
                ProvenanceOrigin::Manual,
                thread.map(str::to_string),
            )
            .expect("create grouped task");
        domain
            .set_status(id, HumanStatus::Started)
            .expect("start grouped task");
        row.get_or_insert(id);
    }
    let model = BoardModel::from_domain(&domain, None);
    (domain, model, row.expect("row"))
}

/// Group `model` by thread and put its cursor on the `#ship` sub-header.
pub(super) fn select_ship_header(domain: &mut DomainState, model: &mut BoardModel) -> uuid::Uuid {
    apply_intent(domain, model, BoardIntent::OpenGroupPicker, None).expect("g");
    let thread = model
        .visible_list_picker_options()
        .iter()
        .position(|(_, option)| option.label == "thread")
        .expect("thread grouping");
    apply_intent(domain, model, BoardIntent::SelectListOption(thread), None).expect("pick");
    let header = model
        .queue_view()
        .sections
        .clone()
        .into_iter()
        .flat_map(|section| section.groups)
        .find(|group| group.label == "#ship")
        .expect("#ship group")
        .header_id;
    let index = model
        .visible_ids()
        .iter()
        .position(|id| *id == header)
        .expect("an unfolded sub-header is selectable");
    apply_intent(domain, model, BoardIntent::SelectIndex(index), None).expect("select");
    assert!(model.group_header_selected());
    header
}

pub(super) fn dispatch_reflow_test_click(
    domain: &mut DomainState,
    model: &mut BoardModel,
    reflow_click: &mut ReflowRowClick,
    area: Rect,
    click: MouseEvent,
) {
    reflow_click.observe(&Event::Mouse(click));
    let hits = board_hit_map(area, model);
    let continuing = reflow_click.target(model, area, click).is_some();
    let (_, mode, scrollbar) = board_scrollbar_mouse_route(
        area,
        model,
        &hits,
        reflow_click,
        click,
        &mut false,
        |model, focus| {
            apply_intent(domain, model, focus, None)?;
            Ok::<bool, DomainError>(false)
        },
    )
    .expect("production Down scrollbar route");
    assert!(matches!(scrollbar, ScrollbarMouse::Miss));
    assert!(
        continuing
            || press_on_focused_surface(model, &hits, area, Position::new(click.column, click.row),)
            || press_survives_off_focus(
                map_responsive_board_mouse(model, &hits, area, click).as_ref(),
                mode,
                wide_mouse_focus_intent(model, &hits, area, click).as_ref()
            )
    );
    reflow_click.observe(&Event::Mouse(MouseEvent {
        kind: MouseEventKind::Up(MouseButton::Left),
        ..click
    }));
    let (quit, intent) = board_mouse_click_intent_after_focus(
        area,
        model,
        &hits,
        None,
        reflow_click,
        click,
        |model, focus| {
            apply_intent(domain, model, focus, None)?;
            Ok::<bool, DomainError>(false)
        },
    )
    .expect("route click through production focus handoff");
    assert!(!quit);
    if let Some(intent) = intent {
        apply_intent(domain, model, intent, None).expect("dispatch click");
    }
}

/// [`dispatch_reflow_test_click`], but the released click goes to the seat the app
/// would target, and a preview seat's outer request then reaches the outer board.
pub(super) fn dispatch_preview_test_click(
    domain: &mut DomainState,
    model: &mut BoardModel,
    reflow_click: &mut ReflowRowClick,
    area: Rect,
    click: MouseEvent,
) {
    reflow_click.observe(&Event::Mouse(click));
    let hits = board_hit_map(area, model);
    reflow_click.observe(&Event::Mouse(MouseEvent {
        kind: MouseEventKind::Up(MouseButton::Left),
        ..click
    }));
    let (quit, intent) = board_mouse_click_intent_after_focus(
        area,
        model,
        &hits,
        None,
        reflow_click,
        click,
        |model, focus| {
            apply_intent(domain, model, focus, None)?;
            Ok::<bool, DomainError>(false)
        },
    )
    .expect("route click through production focus handoff");
    assert!(!quit);
    if let Some(intent) = intent {
        let target = mouse_intent_target(model, area, click, &hits, &intent);
        apply_intent(domain, board_intent_target_mut(model, target), intent, None)
            .expect("dispatch click");
    }
    if let Some(request) = model.take_outer_request() {
        apply_intent(domain, model, request, None).expect("outer request");
    }
}

/// A Projects preview at Split whose board is grouped by thread, and the `#ship`
/// sub-header's painted cell.
pub(super) fn split_preview_ship_header(
    area: Rect,
) -> (DomainState, BoardModel, uuid::Uuid, MouseEvent) {
    let (mut domain, mut model, _) = grouped_header_fixture(TaskScope::Project {
        path: "/repos/preview".into(),
    });
    apply_intent(
        &mut domain,
        &mut model,
        BoardIntent::SelectNavTab(NavTab::Projects),
        None,
    )
    .expect("projects");
    stage_right(&mut domain, &mut model, 2);
    let header = select_ship_header(&mut domain, model.input_target_mut());
    apply_intent(&mut domain, &mut model, BoardIntent::StageLeft, None).expect("to Split");
    assert_eq!(model.wide_stage(), crate::ui::tier::WideStage::Split);
    assert!(model.right_seat().is_some(), "the preview stays at Split");
    let hits = board_hit_map(area, &model);
    let cell = hits
        .regions
        .iter()
        .find(|hit| hit.target == crate::ui::render::QueueHitTarget::GroupHeader(header))
        .expect("the preview paints the sub-header")
        .area;
    (domain, model, header, left_click(cell.x + 2, cell.y))
}

/// The painted cell of `target` on the current frame, as a left press.
pub(super) fn press_on(
    area: Rect,
    model: &BoardModel,
    target: crate::ui::render::QueueHitTarget,
) -> MouseEvent {
    let cell = board_hit_map(area, model)
        .regions
        .iter()
        .find(|hit| hit.target == target)
        .unwrap_or_else(|| panic!("{target:?} is painted"))
        .area;
    left_click(cell.x + 2, cell.y)
}

/// Group `model`'s input seat by thread and return its `#ship` and `no thread` headers.
pub(super) fn thread_headers(model: &BoardModel) -> (uuid::Uuid, uuid::Uuid) {
    let groups: Vec<_> = model
        .queue_view()
        .sections
        .clone()
        .into_iter()
        .flat_map(|section| section.groups)
        .collect();
    let find = |label: &str| {
        groups
            .iter()
            .find(|group| group.label == label)
            .expect("sub-header")
            .header_id
    };
    (find("#ship"), find("no thread"))
}

/// Fresh on-disk store for one test, cleaned up on drop.
pub(super) struct TempStore {
    pub(super) dir: PathBuf,
    pub(super) store: TaskStore,
}

impl TempStore {
    pub(super) fn new(label: &str) -> Self {
        use std::time::{SystemTime, UNIX_EPOCH};
        let nanos = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .unwrap()
            .as_nanos();
        let seq = TEMP_DIR_SEQ.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
        let dir = env::temp_dir().join(format!("tsk-{label}-{nanos}-{seq}"));
        std::fs::create_dir_all(&dir).unwrap();
        let store = TaskStore::new(&dir);
        TempStore { dir, store }
    }
}

impl Drop for TempStore {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.dir);
    }
}

/// Seed a task with `steps`, persist it, and open its page with a store-backed board.
pub(super) fn step_order_fixture(
    label: &str,
    steps: &[&str],
) -> (TempStore, DomainState, BoardModel, uuid::Uuid) {
    let temp = TempStore::new(label);
    let mut domain = DomainState::new();
    let id = domain
        .create(
            "Order",
            None,
            TaskScope::Global,
            ProvenanceOrigin::Manual,
            None,
        )
        .expect("seed task");
    for text in steps {
        domain.add_step(id, text).expect("seed step");
    }
    temp.store.save(&domain).expect("seed store");
    let mut model = BoardModel::from_domain(&domain, None);
    apply_intent(&mut domain, &mut model, BoardIntent::OpenTaskPage, None).expect("open");
    (temp, domain, model, id)
}

pub(super) fn drive(
    temp: &TempStore,
    domain: &mut DomainState,
    model: &mut BoardModel,
    recovery: &mut SaveRecovery<DomainState>,
    intents: impl IntoIterator<Item = BoardIntent>,
) {
    for intent in intents {
        handle_board_intent(&temp.store, domain, model, intent.clone(), recovery, false)
            .unwrap_or_else(|error| panic!("{intent:?}: {error}"));
        assert!(!recovery.is_pending(), "{intent:?} saved");
    }
}

pub(super) fn typed(text: &str) -> Vec<BoardIntent> {
    text.chars().map(BoardIntent::EditInsert).collect()
}

pub(super) fn stored_step_texts(temp: &TempStore, id: uuid::Uuid) -> Vec<String> {
    temp.store
        .load()
        .expect("reload")
        .get(id)
        .expect("task")
        .steps
        .iter()
        .map(|step| step.text.clone())
        .collect()
}

/// Area below the 50x18 floor: the board paints resize guidance here.
pub(super) const RESIZE_AREA: Rect = Rect {
    x: 0,
    y: 0,
    width: 49,
    height: 18,
};

/// Host offering two eligible park sources, so Park opens the ambiguity picker.
pub(super) fn board_with_one_task() -> (DomainState, BoardModel) {
    let mut domain = DomainState::new();
    domain
        .create(
            "Behind an open surface",
            None,
            TaskScope::Project {
                path: "/repos/app".into(),
            },
            ProvenanceOrigin::Capture,
            None,
        )
        .expect("create task");
    let mut model = BoardModel::from_domain(&domain, Some(PathBuf::from("/repos/app")));
    model.set_selected_project(Some(PathBuf::from("/repos/app")));
    (domain, model)
}

/// Temp state dir for one open-refresh test.
pub(super) fn temp_state_dir(tag: &str) -> PathBuf {
    use std::fs;
    use std::time::{SystemTime, UNIX_EPOCH};

    let nanos = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap()
        .as_nanos();
    let seq = TEMP_DIR_SEQ.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
    let dir = env::temp_dir().join(format!("tsk-{tag}-{nanos}-{seq}"));
    fs::create_dir_all(&dir).unwrap();
    dir
}
