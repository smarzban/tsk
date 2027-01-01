//! Session-only board state, forms, selection, and recovery presentation.

mod all;
mod branch_cache;
mod cards;
mod chrome_state;
mod complete;
mod envs;
mod filter_pickers;
mod form;
mod gesture;
mod homes;
mod navigation;
mod project_picker;
mod quick_add;
mod recovery;
mod runs;
mod state;
mod steps;
mod task_pickers;
mod view;

#[cfg(test)]
mod tests;

use std::cell::Cell;
use std::collections::{BTreeSet, HashMap, HashSet};
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};
use std::time::{Instant, SystemTime};

use uuid::Uuid;

use crate::context::InvocationSnapshot;
use crate::domain::{DomainState, Task, TaskScope};
use crate::linked_branches::LinkedBranches;
use crate::scope::paths_equivalent;
use crate::ui::envs::SharedEnvLinks;
use crate::ui::input::BoardIntent;
use crate::ui::mouse::BoardPopup;
pub use crate::ui::queue::BoardTab;
use crate::ui::queue::{BoardFilter, DeskFilter, EnvFilter, ProjectSort};
use crate::ui::tier::{FocusedSurface, WideStage};
use crate::worker_hub::WorkerWaker;

pub use super::snapshot::BoardSnapshot;
use super::view_cache::DerivedViewCache;

pub use self::all::{AllFolds, AllHome, AllView, Lens, Said};
pub(in crate::ui::board) use self::branch_cache::Repository;
pub use self::branch_cache::REFRESHING_BRANCHES;
use self::branch_cache::{BasePickerResult, BasePickerWorker, DefaultBranchCache};
pub use self::cards::{
    BulkCleanup, CleanupPr, CleanupPrompt, CleanupRow, DispatchPrompt, RelaunchPrompt,
    StartAnywayPrompt,
};
pub(super) use self::chrome_state::{PendingDelete, StatusChrome, DELETE_NOTICE_TTL};
pub(in crate::ui::board) use self::complete::NameState;
pub use self::complete::{Completion, Suggestion};
pub(crate) use self::envs::{LaunchAnswer, RUNS_ON};
pub use self::filter_pickers::{AfterKey, ListPickerKind, ListPickerOption, ListPickerValue};
pub(super) use self::filter_pickers::{
    AfterPickerTarget, AssigneePickerTarget, BasePickerTarget, CheckoutPickerTarget,
    EnvPickerTarget, ListPickerState, OnPickerTarget, TYPE_A_NAME,
};
use self::form::PreviewForm;
pub(super) use self::form::{BoardForm, TaskEditSave};
pub(super) use self::gesture::MouseGestureState;
use self::homes::Homes;
pub use self::homes::{HomeChoice, HomeEntry, HomeStatus};
pub(super) use self::navigation::{BoardLocation, DIRTY_TASK_SWITCH_REFUSAL, TYPED_TEXT_REFUSAL};
pub use self::navigation::{FilterTab, ProjectsView};
pub(super) use self::project_picker::ProjectPickerState;
pub use self::project_picker::{project_option_label, PickerTab, ProjectScopeOption};
pub(super) use self::quick_add::{QuickAddSave, QuickAddState};
pub use self::recovery::SaveResolution;
pub use self::runs::{
    nothing_to_dispatch, BulkDispatchRun, CleanupCheck, CleanupCheckFor, CleanupRowState,
    CleanupRun, CleanupRunRow, ConvergedLine, Inspection, LandedInspections, MergedPr,
    PendingLaunch, ReplyRun, ReviewLaunchRun, SharedBulkDispatch, SharedCleanupRun, SharedReplies,
    SharedReviewLaunch, SharedWorkspaceCloses, SingleDispatch, WorkspaceCloseRun, CLEANUP_BUSY,
    FINISHING_CLEANUP,
};
pub(super) use self::state::{
    ActiveModal, ActiveSurface, FieldState, InlineInput, PageFocus, PickerReturn,
    SaveRecoveryState, UiState,
};
pub(super) use self::steps::{
    steps_scroll_to_cursor, steps_scroll_to_row, StepEditor, StepEditorSave, StepsPageState,
};
pub use self::view::BoardLayout;
use self::view::SelectionRetarget;

pub const BOARD_TITLE: &str = "Tasks";

/// Board chrome input mode (normal list vs field edit).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum BoardInputMode {
    #[default]
    Normal,
    EditTitle,
    EditNotes,
    /// The task page footer's optional thread name is selected, ready for Enter or a second
    /// click to enter its text editor without ending the enclosing task edit session.
    SelectThread,
    /// The task page footer's dispatch base is selected. Enter opens the branch picker.
    SelectBase,
    /// The task page footer's checkout is selected. Enter opens its picker.
    SelectCheckout,
    /// The task page footer's `runs on` is selected. Enter opens the environment picker.
    SelectEnv,
    /// The task page footer's `after` list is selected. Enter opens the task picker.
    SelectAfter,
    /// The task page footer's optional due day is selected, ready for Enter or a second click
    /// to enter its text editor without ending the enclosing task edit session.
    SelectDue,
    /// The task page footer's optional thread name owns its text cursor.
    EditThread,
    /// The task page footer's optional due day owns its text cursor.
    EditDue,
    /// The scope row of an open task form owns focus.
    EditScope,
    /// The assignee field cycles defined agent profiles plus unassigned.
    EditAssignee,
    /// A task/capture form footer chooser. The retained form focus identifies Scope or
    /// Assignee, and Esc returns to that parent field without applying the highlight.
    FormDropdown,
    /// The launch card owns input: a two-choice modal raised at most once per session
    /// when the invocation default resolved to an archived project.
    LaunchCard,
    /// The sync card owns input: a change that Home did not take awaits a choice.
    SyncCard,
    /// What was typed on a board that closed owns input, until it is copied and discarded.
    TypedCard,
    /// A cursor-pinned clean worktree is awaiting y/n/Esc cleanup choice.
    CleanupConfirm,
    /// A dirty worktree can only be kept and completed, or cancelled.
    CleanupDirtyConfirm,
    /// The bulk dispatch card over a marked set is awaiting y/Esc.
    DispatchConfirm,
    /// The task page is open in view mode: the full-page surface shows the bound task and
    /// no field owns the cursor. Verbs act on the task; `e`/`n`/Tab enter field edits. A
    /// click does NOT: field regions are inert in this state, and only move focus once one
    /// of the edit states is already open (see the mouse mapper's form-field arms).
    TaskPage,
    /// Expanded quick-add has selected a staged step or its trailing `+ step` control. This
    /// must never resolve to the board's Normal mode: the full-frame capture owns every key.
    CapturePage,
    /// A one-line add/rename step draft owns input in its own row in the steps section. It is
    /// a Title-like [`crate::ui::edit::EditBuffer`] carried on the page form's steps state,
    /// not one of the three task-form fields: Enter applies the domain command, Shift+Enter
    /// adds and reopens an empty next row, and Esc cancels. The draft and this mode outlive
    /// the save call until confirmed sync closes or reopens it; every close returns to
    /// [`BoardInputMode::TaskPage`].
    EditStep,
    /// Modal selection over the session project-scope options.
    ProjectPicker,
    /// Board persistence failed; only navigation plus Retry/Cancel are available.
    SaveRecovery,
    /// Searchable command palette is open.
    Palette,
    /// The help card is open.
    Help,
    /// A searchable list picker owns input (project-board thread filter, projects
    /// index View selector). Query typing, movement, Enter applies, Esc cancels.
    ListPicker,
    /// The active board lens's search field owns text input until Enter or Esc.
    Search,
    /// Single-line status-row capture from board `+`.
    QuickAdd,
    /// The block card (`ctrl+b`) owns input: why, on and needs.
    BlockCard,
    /// The task page's reply box under the last reply owns input.
    EditReply,
    /// The inline project title editor on a Projects view or project picker row owns input.
    EditProjectTitle,
}

/// Result of applying a [`BoardIntent`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum IntentOutcome {
    /// No durable domain change.
    None,
    /// Domain mutated; caller should persist via Task Store and may refresh.
    Persist,
    /// Persistence already succeeded through the save-recovery boundary.
    Persisted,
    /// The change to take back is in the history of the machine that has this board's store.
    UndoElsewhere,
    /// The delete that a notice names is to take back there, and nothing else.
    UndoDeleteElsewhere,
    /// Leave the board UI.
    Quit,
}

/// Pure board presentation state for one open session.
///
/// Session-only UI state lives here and is never written under the task store or
/// plugin config dirs. Visible rows come from [`queue::query`]; selection is
/// id-pinned and reanchored via [`selection::reanchor`].
#[derive(Debug, Clone)]
pub struct BoardModel {
    /// Tasks, archived project paths, and project titles from the store, shared with the
    /// domain state and with a preview seat. A titled project shows its title wherever the
    /// board names it; archived paths let the lens query hide tasks without the records.
    pub(super) snapshot: Arc<BoardSnapshot>,
    /// The last queue view and visible rows, reused while their inputs are unchanged.
    view_cache: DerivedViewCache,
    /// Layered input state machine (overrides, recovery, modal, picker, inline, surface).
    pub(super) ui: UiState,
    /// Status-row, delete-notice, undo-hint, and armed-delete chrome state.
    pub(super) chrome: StatusChrome,
    /// Mouse press, text-selection, and double-click tracking state.
    pub(super) gesture: MouseGestureState,
    /// The wide split's preview page for the selected task, as a fresh page session would
    /// open it, keyed by the snapshot, the task, and the agent names it was built from.
    preview_form: std::cell::RefCell<Option<PreviewForm>>,
    /// Person names removed from the assignee picker, from the store.
    pub(super) hidden_assignees: BTreeSet<String>,
    /// Tasks whose dispatch works, or worked, in the project's own folder.
    pub(in crate::ui::board) dispatched_in_folder: HashSet<Uuid>,
    /// Defined profile names loaded once for this session.
    pub(super) agent_names: Vec<String>,
    pub(super) this_repo: Option<PathBuf>,
    default_branches: DefaultBranchCache,
    pub(in crate::ui::board) linked_branches: LinkedBranches,
    /// How the machines that joined this board are doing, shared with the project preview.
    pub(super) env_links: SharedEnvLinks,
    /// The owner opened it, and no agent.
    pub(super) of_the_owner: bool,
    /// Set while an intent is applied, and taken right after it.
    pub(in crate::ui::board) launch_answer: Option<LaunchAnswer>,
    /// Session board location (active surface). Not durable.
    pub(super) board_location: BoardLocation,
    /// Slot 2 identity, independent from the active surface (for example after switching to
    /// Desk or the Projects index). Not durable.
    pub(super) selected_project: Option<PathBuf>,
    /// Wide-slider stage. Focus and single-pane presentation derive from it. Session-only.
    pub(super) wide_stage: WideStage,
    /// Stage `Enter` (or a row double-click) left for the full task page; `Esc` returns there.
    pub(super) stage_origin: Option<WideStage>,
    /// The project board's session filter (thread AND assignee). It narrows every status
    /// section and is cleared whenever the selected project changes.
    pub(super) filter: BoardFilter,
    /// The desk's session project + thread filter (bare `t` on the desk).
    pub(super) desk_filter: DeskFilter,
    /// The machine this board is looked at for, on every surface. Session-only: it is no task's
    /// own, and nothing that is made or started takes it.
    pub(super) viewed: EnvFilter,
    /// Session group / sort / fold state of the desk, project boards, and thread View.
    pub(super) desk_layout: BoardLayout,
    pub(super) project_layout: BoardLayout,
    pub(super) thread_view_layout: BoardLayout,
    pub(super) assignee_view_layout: BoardLayout,
    /// `[board]` from `config.toml`, kept so a fresh preview seat starts from it too.
    pub(super) layout_defaults: crate::agents::BoardDefaults,
    /// `z`: board rows paint without their `└─` message lines. Session-only; it starts from
    /// `[board] messages` and is never written back.
    pub(super) messages_hidden: bool,
    /// The projects index's View: the project overview, or one cross-project thread.
    pub(super) projects_view: ProjectsView,
    /// The active lens's content-search query. Session-only.
    pub(super) search_query: String,
    /// Whether Enter pinned the query and returned input to the board. Session-only.
    pub(super) search_pinned: bool,
    /// The projects index's selected row cursor. Session-only.
    pub(super) projects_selected: usize,
    /// The order of the project picker and the Projects view. Session-only.
    pub(super) project_sort: ProjectSort,
    base_picker_results: Arc<Mutex<Vec<BasePickerResult>>>,
    base_picker_workers: Arc<Mutex<HashMap<Repository, BasePickerWorker>>>,
    /// Whether the done drawer lists completed tasks. Session-only.
    pub(super) drawer_open: bool,
    /// The done drawer's archived group starts collapsed on every launch. Session-only.
    pub(super) archived_collapsed: bool,
    /// The ON DECK inbox group starts expanded. Session-only.
    pub(super) inbox_collapsed: bool,
    /// The launch card is shown at most once per session, whichever choice was made.
    pub(super) launch_card_shown: bool,
    /// Session quick-add default override (desk after "keep archived"). Session-only.
    pub(super) session_default_scope: Option<TaskScope>,
    /// Accordion/takeover detail open on this task id, if any. Session-only.
    pub(super) detail_open: Option<Uuid>,
    /// Id-pinned selection into the queue-visible row set.
    pub(super) selection_id: Option<Uuid>,
    /// Whether explicit task marking controls own Space, shifted arrows, and row clicks.
    mark_mode: bool,
    /// Session-only tasks included in the next bulk verb. Every id remains visible in this lens.
    pub(super) marked_ids: BTreeSet<Uuid>,
    /// A preview seat's request for the outer board (a sub-header opening a thread view
    /// that only the outer board can show). Drained by the dispatcher after each intent.
    pub(super) outer_request: Option<BoardIntent>,
    /// The Homes whose boards are open in this terminal, when there are several.
    pub(super) homes: Homes,
    /// Furthest cleanup-card scroll the last painted card could show (renderer-recorded).
    pub(super) cleanup_max_scroll: Cell<usize>,
    /// The painted cleanup card's option rows, so `↑`/`↓` scroll the selection into view.
    pub(super) cleanup_layout: std::cell::RefCell<crate::ui::render::CleanupLayout>,
    /// The one active board form. It is present for expanded quick-add and task editing alike;
    /// task identity or invocation context are held inside it and never rebound after open.
    pub(super) form: Option<BoardForm>,
    /// The status-row quick-add draft. It remains while its expanded form is open so Esc can
    /// return to the line without reconstructing its snapshot or cursor state.
    pub(super) quick_add: Option<QuickAddState>,
    /// A quick-add create waiting for the app save boundary to confirm persistence.
    pub(super) quick_add_save: Option<QuickAddSave>,
    /// A task-form edit waiting for the app save boundary to confirm persistence.
    pub(super) task_edit_save: Option<TaskEditSave>,
    /// The app save boundary holds task-form release across its inner reducer sync.
    pub(super) hold_task_edit_save: bool,
    /// The full board's release check; quick capture and the right seat carry none.
    pub(super) update_check: Option<crate::update::UpdateCheck>,
    /// Wakes the board's loop when work this board started off it lands.
    pub(super) worker_waker: WorkerWaker,
    /// A confirmed cleanup whose host work runs off the event loop. Outlives its card: Esc
    /// hides the card and the status row reports progress until the run finishes.
    pub(super) cleanup_run: SharedCleanupRun,
    /// Quit waits here while a cleanup run finishes its git and Herdr steps, up to this bound.
    pub(super) quit_after_cleanup: Option<Instant>,
    /// A reply-box `ctrl+s` whose reply save failed: the task to start once Retry saves it.
    /// Cancel drops it. Session-only.
    pub pending_reply_start: Option<Uuid>,
    /// A reply-box `ctrl+s` to a running agent whose save failed: the task whose reply goes
    /// to its agent once Retry saves it. Cancel drops it. Session-only.
    pub pending_reply_delivery: Option<Uuid>,
    /// A status change outside the reply box (`ctrl+b`, palette set status, a marked start)
    /// whose save failed: each task whose open record it closes, with how many records that
    /// task had closed before, so Retry can send what the record owes its agent. Cancel drops
    /// it. Session-only.
    pub pending_closing: Vec<(Uuid, usize)>,
    /// `y` on the start-anyway card: the replayed start skips the after check once.
    pub start_anyway: bool,
    /// What a completion's save released (`T203 started · T202 done`), joined onto the cleanup
    /// summary that owns the status row once the cleanup lands.
    pub released_note: Option<String>,
    /// Marked tasks in the order they were marked, for **chain in order**.
    pub(super) mark_order: Vec<Uuid>,
    /// A bulk dispatch whose launches are still landing. One slot shared by the outer board and
    /// its project preview, so dropping or rebinding the preview never loses a running batch.
    pub(super) bulk_dispatch: SharedBulkDispatch,
    /// Replies and closing messages still being sent to running agents, shared with the
    /// project preview.
    pub(super) replies: SharedReplies,
    pub(super) workspace_closes: SharedWorkspaceCloses,
    /// A reviewer launch (`ctrl+w`) still running off the event loop, shared with the
    /// project preview.
    pub(super) review_launch: SharedReviewLaunch,
    /// A `ctrl+d` waiting on its cleanup card's inspections, which run off the event loop.
    pub(super) cleanup_check: Option<CleanupCheck>,
    /// Inspections that landed, for the `ctrl+d` they ran for to open its card from, once.
    pub(super) landed_inspections: Option<LandedInspections>,
    /// List viewport offset. Scrollbar click/drag writes it; row click leaves it.
    pub(super) list_scroll: Cell<usize>,
    /// When true, the next paint nudges `list_scroll` so the selection is on screen
    /// (keyboard / reanchor). Row click and scrollbar leave it false.
    pub(super) follow_list: Cell<bool>,
    /// Furthest list scroll the last painted frame could show (renderer-recorded).
    pub(super) list_max_scroll: Cell<usize>,
    /// The narrow project board that owns the right column while the projects overview is in
    /// Split or Rail. It is a full board session rather than a second durable state document.
    pub(super) right_seat: Option<Box<BoardModel>>,
    /// Marks a nested board so its own FullBoard stage still behaves as a narrow live surface.
    pub(super) preview_seat: bool,
    /// Whether the last app-boundary presentation was wide enough to paint a split frame.
    /// A parked preview keeps its session while input returns to the painted index.
    pub(super) frame_wide: Cell<bool>,
    /// Set when work outside an input event changed what the board paints: a landed
    /// background result, an expired notice, or a merge from disk. The event loop takes it
    /// to decide whether the next frame needs a paint.
    pub(super) repaint_requested: Cell<bool>,
    /// A fixed clock for every age the board paints; `None` reads the wall clock. Tests and
    /// goldens pin it so no frame depends on today's date.
    clock: Option<SystemTime>,
}

impl BoardModel {
    /// The time every painted age is measured against.
    pub fn now(&self) -> SystemTime {
        self.clock.unwrap_or_else(SystemTime::now)
    }

    /// Pin the board's clock (tests and goldens); `None` returns to the wall clock.
    pub fn set_clock(&mut self, clock: Option<SystemTime>) {
        self.clock = clock;
        if let Some(right) = self.right_seat.as_deref_mut() {
            right.set_clock(clock);
        }
    }

    /// Build a board model with queue-local session state only. The desk is the
    /// default destination; [`Self::from_domain`] applies directory-aware startup.
    pub fn from_tasks(tasks: Vec<Task>, this_repo: Option<PathBuf>) -> Self {
        Self::from_snapshot(Arc::new(BoardSnapshot::from_tasks(tasks)), this_repo)
    }

    /// A board over a shared snapshot: no task is copied.
    pub(crate) fn from_snapshot(snapshot: Arc<BoardSnapshot>, this_repo: Option<PathBuf>) -> Self {
        let mut model = Self {
            clock: None,
            snapshot,
            view_cache: DerivedViewCache::default(),
            ui: UiState::default(),
            chrome: StatusChrome::default(),
            gesture: MouseGestureState::default(),
            preview_form: std::cell::RefCell::new(None),
            hidden_assignees: BTreeSet::new(),
            dispatched_in_folder: HashSet::new(),
            agent_names: Vec::new(),
            this_repo: this_repo.clone(),
            default_branches: DefaultBranchCache::default(),
            linked_branches: LinkedBranches::default(),
            env_links: SharedEnvLinks::default(),
            of_the_owner: true,
            launch_answer: None,
            board_location: BoardLocation::Desk,
            selected_project: this_repo,
            wide_stage: WideStage::FullBoard,
            stage_origin: None,
            filter: BoardFilter::default(),
            desk_filter: DeskFilter::default(),
            viewed: EnvFilter::default(),
            desk_layout: BoardLayout::default(),
            project_layout: BoardLayout::default(),
            thread_view_layout: BoardLayout::default(),
            assignee_view_layout: BoardLayout::default(),
            layout_defaults: crate::agents::BoardDefaults::default(),
            messages_hidden: false,
            projects_view: ProjectsView::Overview,
            search_query: String::new(),
            search_pinned: false,
            projects_selected: 0,
            project_sort: ProjectSort::default(),
            base_picker_results: Arc::default(),
            base_picker_workers: Arc::default(),
            drawer_open: false,
            archived_collapsed: true,
            inbox_collapsed: false,
            launch_card_shown: false,
            session_default_scope: None,
            detail_open: None,
            selection_id: None,
            mark_mode: false,
            marked_ids: BTreeSet::new(),
            outer_request: None,
            homes: Homes::default(),
            cleanup_max_scroll: Cell::new(usize::MAX),
            cleanup_layout: std::cell::RefCell::default(),
            form: None,
            quick_add: None,
            quick_add_save: None,
            task_edit_save: None,
            hold_task_edit_save: false,
            update_check: None,
            worker_waker: WorkerWaker::none(),
            cleanup_run: SharedCleanupRun::default(),
            quit_after_cleanup: None,
            pending_reply_start: None,
            pending_reply_delivery: None,
            pending_closing: Vec::new(),
            start_anyway: false,
            released_note: None,
            mark_order: Vec::new(),
            bulk_dispatch: SharedBulkDispatch::default(),
            replies: SharedReplies::default(),
            workspace_closes: SharedWorkspaceCloses::default(),
            review_launch: SharedReviewLaunch::default(),
            cleanup_check: None,
            landed_inspections: None,
            right_seat: None,
            preview_seat: false,
            frame_wide: Cell::new(true),
            repaint_requested: Cell::new(false),
            list_scroll: Cell::new(0),
            follow_list: Cell::new(true),
            list_max_scroll: Cell::new(0),
        };
        model.seed_selection();
        model
    }

    /// Snapshot tasks from domain state and open a supplied project when it is live.
    pub fn from_domain(state: &DomainState, this_repo: Option<PathBuf>) -> Self {
        Self::from_domain_with_start(state, this_repo, true)
    }

    /// Snapshot tasks using the invocation's project candidate and default scope.
    ///
    /// A Git invocation opens its project. Outside Git, Desk opens while the current
    /// directory remains selected in project slot 2 and Desk remains quick-add's default.
    pub fn from_domain_for_snapshot(state: &DomainState, snapshot: &InvocationSnapshot) -> Self {
        let start_in_project = matches!(snapshot.default_scope, TaskScope::Project { .. });
        // The board navigates and offers the stored identity of an aliased launch repo
        // (`/tmp/x` for `/private/tmp/x`); the snapshot keeps the launch spelling for `!p`.
        let this_repo = snapshot.this_repo.clone().map(|repo| {
            crate::scope::stored_spelling(state, &repo.to_string_lossy())
                .map_or(repo, PathBuf::from)
        });
        let mut model = Self::from_domain_with_start(state, this_repo, start_in_project);
        model.session_default_scope = Some(snapshot.default_scope.clone());
        model
    }

    fn from_domain_with_start(
        state: &DomainState,
        this_repo: Option<PathBuf>,
        start_in_project: bool,
    ) -> Self {
        let mut model = Self::from_snapshot(Arc::new(BoardSnapshot::from_domain(state)), this_repo);
        model.hidden_assignees = state.hidden_assignees().clone();
        if let Some(repo) = model.this_repo.clone() {
            if model.is_archived_project_path(&repo) {
                model.selected_project = None;
            } else if start_in_project {
                let previous_visible = model.visible_ids();
                model.board_location = BoardLocation::Project(repo);
                model.reanchor_selection(None, &previous_visible);
                model.seed_selection();
            }
        }
        model
    }

    /// Navigation is never yanked by saves or background merges: a save reanchors the
    /// pin only when the current destination already renders the saved task, and no
    /// path switches the board to another project merely to reveal a row.
    ///
    /// Replace task snapshot from domain (after mutation) and reanchor selection by id.
    pub fn sync_from_domain(&mut self, state: &DomainState) {
        self.request_repaint();
        // Capture the prior visible order before the snapshot is replaced, so reanchoring
        // can still see where the selection used to live. Project rows are derived from task
        // order, so the cursor needs a path anchor as well: an arriving project above it must
        // not silently change which preview seat the user is looking at.
        let previous = self.selection_id;
        let previous_visible = self.visible_ids();
        let previous_project_path = self
            .projects_overview()
            .then(|| self.selected_project_row().map(|row| row.path))
            .flatten();
        let previous_id_set: HashSet<Uuid> =
            self.snapshot.tasks().iter().map(|task| task.id).collect();
        // Dispatch refreshes origin/HEAD in the task repository. Do not keep a footer
        // cached before that fetch, and do not invalidate on ordinary unchanged reloads.
        let prior_dispatches = self
            .snapshot
            .tasks()
            .iter()
            .filter_map(|task| task.dispatch.as_ref().map(|record| (task.id, record)))
            .collect::<HashMap<_, _>>();
        for task in state.tasks() {
            if prior_dispatches.get(&task.id).copied() != task.dispatch.as_ref() {
                if let Some(here) = state.checkout_for(&task.scope, None) {
                    self.default_branches.invalidate(Path::new(here));
                }
            }
        }
        self.snapshot = Arc::new(BoardSnapshot::from_domain(state));
        if let Some(quick_add) = self.quick_add.as_mut() {
            quick_add.names.known.take();
            quick_add.names.branches.borrow_mut().clear();
        }
        self.drop_stale_view();
        self.hidden_assignees = state.hidden_assignees().clone();
        self.dispatched_in_folder = state
            .tasks()
            .iter()
            .filter(|task| state.dispatched_in_folder(task))
            .map(|task| task.id)
            .collect();
        if self
            .chrome
            .undo_hint
            .as_ref()
            .is_some_and(|entry| !state.undo_entry_is_live_top(entry))
        {
            self.chrome.undo_hint = None;
        }
        if let Some(previous_path) = previous_project_path.as_deref() {
            let view = self.queue_view();
            let projects = &view.projects;
            if let Some(index) = projects
                .iter()
                .position(|row| paths_equivalent(&row.path, previous_path))
            {
                self.projects_selected = index;
            } else {
                self.projects_selected =
                    self.projects_selected.min(projects.len().saturating_sub(1));
            }
        }
        if let Some(right) = self.right_seat.as_mut() {
            right.sync_from_domain(state);
        }
        let new_ids: Vec<Uuid> = self
            .snapshot
            .tasks()
            .iter()
            .filter(|task| !previous_id_set.contains(&task.id))
            .map(|task| task.id)
            .collect();
        // A merge (or this board's own picker verb) may archive the project slot 2 is
        // showing: reset the destination to the desk and name the project on the status
        // row. The quick-add default is guarded at `OpenCapture`, which never resolves to
        // an archived project, so the session default is left alone here.
        // A read-only focus whose project came back (picker, CLI, or a sibling process)
        // becomes an ordinary project board: tab, dim rows and verbs all follow.
        if let BoardLocation::ArchivedProject(path) = &self.board_location {
            if !self.is_archived_project_path(path) {
                self.selected_project = Some(path.clone());
                self.board_location = BoardLocation::Project(path.clone());
            }
        }
        let focus_archived = match &self.board_location {
            BoardLocation::Project(path) => self.is_archived_project_path(path),
            // A read-only focus is deliberately on an archived project (AC-41): it is
            // not the accident this reset exists for.
            BoardLocation::ArchivedProject(_) | BoardLocation::Desk | BoardLocation::Projects => {
                false
            }
        };
        if focus_archived {
            let name = match &self.board_location {
                BoardLocation::Project(path) => self.project_name(path),
                _ => String::new(),
            };
            self.board_location = BoardLocation::Desk;
            self.selected_project = None;
            self.set_message(format!("project {name} is archived"));
        }
        self.refresh_project_picker();
        self.refresh_filter_picker();
        self.follow_page_task();
        let pinned_edit = self.task_edit_save.as_ref().map(|pending| pending.id);
        let pinned_quick_add = self.quick_add_save.as_ref().map(|pending| pending.id);
        self.finish_quick_add_save();
        self.refresh_quick_add_on_sync(state);
        self.finish_task_edit_save();
        self.finish_step_editor_save();
        self.finish_project_title_save();
        super::block::finish_reply_save(self);
        super::block::flag_stale_row_reply(self);
        super::block::finish_block_card_save(self);
        super::block::freeze_check_fold(self);
        super::block::follow_selected_artifact(self);
        if let Some(id) = pinned_edit.or(pinned_quick_add) {
            // A save this surface just made owns the selection, but navigation never
            // follows it: the pin moves only when the current destination already
            // renders the saved task, otherwise it anchors on the saved id's old
            // position (or the prior pin) so nothing jumps to the first row.
            if self.visible_ids().contains(&id) {
                self.retarget_selection(Some(id), SelectionRetarget::Reanchor);
                self.follow_list.set(true);
            } else {
                let anchor = if previous_visible.contains(&id) {
                    Some(id)
                } else {
                    previous
                };
                self.reanchor_selection(anchor, &previous_visible);
            }
        } else {
            // Tasks merged in from disk are somebody else's work: never move the
            // board's destination or selection toward them. An otherwise-empty view
            // may surface the first one, but only when the current destination already
            // renders it — the desk's global lanes usually do.
            if previous_visible.is_empty() {
                if let Some(id) = new_ids.first() {
                    if self.visible_ids().contains(id) {
                        self.retarget_selection(Some(*id), SelectionRetarget::Reanchor);
                        self.follow_list.set(true);
                    }
                }
            }
            self.reanchor_selection(previous, &previous_visible);
        }
        if self.projects_preview_active() {
            // Rebinding clones the complete task snapshot and resets the transient seat. Keep
            // the same-path seat untouched, both to preserve its session and to avoid turning a
            // background task sync into a dirty-project switch refusal.
            let selected_path = self.selected_project_row().map(|row| row.path);
            let seat_path = self
                .right_seat
                .as_ref()
                .and_then(|right| right.active_project())
                .map(Path::to_path_buf);
            let path_changed = match (previous_project_path.as_deref(), selected_path.as_deref()) {
                (Some(previous), Some(current)) => !paths_equivalent(previous, current),
                (Some(_), None) => true,
                _ => false,
            };
            let seat_needs_binding = match (selected_path.as_deref(), seat_path.as_deref()) {
                (Some(selected), Some(seat)) => {
                    !paths_equivalent(selected, &seat.to_string_lossy())
                }
                (None, None) => false,
                _ => true,
            };
            let seat_dirty = self
                .right_seat
                .as_ref()
                .is_some_and(|right| right.has_unsaved_work());
            let mut bind_refused = false;
            if path_changed || (seat_needs_binding && !seat_dirty) {
                if seat_dirty && selected_path.is_none() {
                    // There is no row for the dirty seat to refuse through bind_project_preview.
                    // Keep its parked session and report the same guarded switch once.
                    self.set_message(DIRTY_TASK_SWITCH_REFUSAL);
                    bind_refused = true;
                } else {
                    bind_refused = !self.bind_project_preview();
                }
            }
            if path_changed && bind_refused && seat_dirty {
                // A dirty seat owns the old project even when the cursor was clamped to a
                // different row after that project disappeared. Re-anchor the cursor to the
                // seat when its row still exists; otherwise keep the clamped cursor above.
                if let Some(seat_path) = seat_path.as_deref() {
                    let view = self.queue_view();
                    let projects = &view.projects;
                    if let Some(index) = projects
                        .iter()
                        .position(|row| paths_equivalent(&row.path, &seat_path.to_string_lossy()))
                    {
                        self.projects_selected = index;
                    }
                }
            }
        }
        let visible = self.visible_ids();
        self.marked_ids.retain(|id| visible.contains(id));
        let marked = &self.marked_ids;
        self.mark_order.retain(|id| marked.contains(id));
    }

    /// Current input mode (normal vs edit field).
    pub fn input_mode(&self) -> BoardInputMode {
        if let Some(right) = self
            .right_seat
            .as_deref()
            .filter(|_| self.project_right_seat_focused())
        {
            return right.input_mode_local();
        }
        self.input_mode_local()
    }

    fn input_mode_local(&self) -> BoardInputMode {
        self.ui
            .project(self.focused_surface() == FocusedSurface::Board)
    }

    /// Current detail popup (status picker or more menu).
    pub fn popup(&self) -> BoardPopup {
        self.ui.popup()
    }

    /// Dismiss help and restore the non-input surface it covered.
    pub fn close_help(&mut self) {
        self.ui.close_help();
    }

    pub(super) fn set_help_max_scroll(&self, max_scroll: usize) {
        if let Some(help) = self.ui.help() {
            help.max_scroll.set(max_scroll);
        }
    }

    /// Enter a task/capture page focus while asserting its required form state exists.
    /// Returning to `QuickAdd` goes through `ui.set_quick_add()`, leaving a retained
    /// capture form valid as a stash.
    pub(in crate::ui::board) fn set_page(&mut self, focus: PageFocus) {
        debug_assert!(
            self.form.is_some(),
            "PageFocus::{focus:?} requires an active BoardForm"
        );
        match focus {
            PageFocus::Step => debug_assert!(
                self.form
                    .as_ref()
                    .is_some_and(|form| form.steps.editor.is_some()),
                "PageFocus::Step requires an active step editor"
            ),
            PageFocus::Reply => debug_assert!(
                self.form
                    .as_ref()
                    .is_some_and(|form| form.block.reply.is_some()),
                "PageFocus::Reply requires an active page reply editor"
            ),
            _ => {}
        }
        self.ui.set_page(focus);
    }

    pub fn close_popup(&mut self) {
        if self.ui.recovery.is_some() {
            return;
        }
        let cleanup = matches!(
            self.ui.modal,
            Some(ActiveModal::Cleanup(_) | ActiveModal::Dispatch(_))
        );
        self.ui.modal = None;
        if cleanup {
            self.clear_message();
        }
    }

    /// Ask the event loop for a paint: something outside an input event changed the frame.
    pub fn request_repaint(&self) {
        self.repaint_requested.set(true);
    }

    pub fn take_repaint_request(&self) -> bool {
        let own = self.repaint_requested.replace(false) | self.default_branches.take_landed();
        let nested = self
            .right_seat
            .as_deref()
            .is_some_and(BoardModel::take_repaint_request);
        own || nested
    }
}
