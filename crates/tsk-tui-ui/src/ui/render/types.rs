//! Shared frame model, overlay, navigation, and hit-map types.

use std::collections::{BTreeMap, BTreeSet};
use std::sync::Arc;
use std::time::SystemTime;

use ratatui_core::layout::Rect;
use uuid::Uuid;

use crate::domain::Task;
use crate::ui::capture::CaptureField;
use crate::ui::envs::EnvPaint;
use crate::ui::queue::{AllQueue, HomeRow, NavTab, ProjectRow, QueueView};

use super::overlays::{AfterPickerPaint, CleanupCardLine, CleanupLayout, CleanupTitle};

// ---------------------------------------------------------------------------
// Full-frame queue board
// ---------------------------------------------------------------------------

/// One verb-bar entry (key chord + short label).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct VerbEntry<'a> {
    pub key: &'a str,
    pub label: &'a str,
    /// How readily the entry leaves a footer too narrow for it ([`fit_verbs`]). `0` is
    /// essential (the primary action, save, the way out, `? help`) and stays (all but
    /// [`COMMANDS_VERB`], which goes when the essentials overflow); otherwise the
    /// highest number goes first, the rightmost among equals.
    pub shed: u8,
}

/// `: commands`, the palette's footer seat beside `? help`. It is essential like `? help`, but a
/// footer too narrow for its essentials drops it first ([`fit_verbs`]).
pub const COMMANDS_VERB: VerbEntry<'static> = VerbEntry {
    key: ":",
    label: "commands",
    shed: 0,
};

/// `o open`, on a task page with an artifact selected. It is a bare key, unlike `ctrl+o inbox`,
/// so the bar and its clicks compare the whole entry rather than the letter.
pub const OPEN_ARTIFACT_VERB: VerbEntry<'static> = VerbEntry {
    key: "o",
    label: "open",
    shed: 0,
};

/// One palette command row for overlay paint.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PaletteCommandRow {
    pub label: String,
    pub selected: bool,
}

/// One steps step as the task page paints it: done flag + text, already extracted
/// from storage by the view model. The page payload consumes these views and never the
/// raw `Task.steps`, so later surfaces swap consumers without touching storage.
#[derive(Debug, Clone)]
pub struct StepView {
    pub done: bool,
    /// Word-boundary wrapped text rows. The first carries the step glyph, later rows align
    /// under its text so step content never truncates at the page edge.
    pub rows: Vec<String>,
    /// A positioned add draft painted between stored steps (`ctrl+a` below a selected
    /// step). It is not a stored step: cursor, mark, count, and hit indices skip it.
    pub inserted: bool,
}

/// One painted row of a task-page section (BLOCKED, REVIEW, PAPER TRAIL), and what a click on
/// it does. Rows come pre-wrapped.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct BlockPageRow {
    pub text: String,
    pub kind: BlockRowKind,
    /// The first row of the selected ring stop carries the `▸` gutter.
    pub selected: bool,
    pub target: Option<QueueHitTarget>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum BlockRowKind {
    Plain,
    Dim,
    Bold,
    /// The full-width rule closing the section above the notes.
    Rule,
}

/// The task page's in-place step editor. Its rows replace the selected stored step's text, or
/// follow the stored rows while an add is pending, so the editor never takes over the footer.
#[derive(Debug, Clone)]
pub struct InlineStepEditor<'a> {
    pub index: usize,
    pub cursor_row: u16,
    pub cursor_col: u16,
    pub refusal: Option<&'a str>,
}

/// A focused one-line input in the board's shared bottom slot. The slot reserves
/// breathing rows around the status-row input, places the cursor after the two-cell
/// prompt, and keeps any refusal on the line itself. New one-line capture surfaces
/// supply their text, placeholder, and optional message rather than creating their
/// own footer geometry.
#[derive(Debug, Clone)]
pub struct BottomInputSlot<'a> {
    pub text: String,
    pub cursor_col: u16,
    pub placeholder: &'static str,
    pub refusal: Option<&'a str>,
    /// A contextual refusal that needs its own row above the input. Empty-text
    /// refusals belong in `refusal` so they never cover the cursor.
    pub message: Option<&'a str>,
    /// Wrapped continuation rows painting ABOVE the input line, top row first.
    /// Empty for single-line drafts; a multiline draft also suppresses `message`,
    /// which shares those rows.
    pub above_rows: Vec<String>,
    /// Vertical offset of the terminal caret above the input line (0 = on it).
    pub cursor_row_offset: u16,
}

impl<'a> BottomInputSlot<'a> {
    /// The single-line shape every existing editor paints.
    pub fn single_line(text: String, cursor_col: u16, placeholder: &'static str) -> Self {
        Self {
            text,
            cursor_col,
            placeholder,
            refusal: None,
            message: None,
            above_rows: Vec::new(),
            cursor_row_offset: 0,
        }
    }
}

/// Transient overlay painted above the queue frame (palette, help, scope dropdown).
/// Variant payloads live one per frame and rebuild each paint, so the size
/// difference between them is not worth boxing.
#[allow(clippy::large_enum_variant)]
#[derive(Debug, Clone, Default)]
pub enum QueueOverlay<'a> {
    #[default]
    None,
    /// Searchable command palette (`:`).
    Palette {
        query: &'a str,
        commands: &'a [PaletteCommandRow],
    },
    /// Help card (`?`).
    Help {
        query: &'a str,
        lines: &'a [String],
        /// First list row in view; the painter clamps it to the rows that fit.
        scroll: usize,
    },
    /// Launch card: the two-choice archived-project modal.
    /// The block card: why, on and needs for the cursor task or a marked set.
    BlockCard(BlockCardPaint),
    /// A decision card: dispatched worktree cleanup (the cursor task or a marked set), and the
    /// relaunch, start-anyway and bulk start cards, which share its layout and option selector.
    CleanupConfirm {
        title: CleanupTitle,
        lines: Vec<CleanupCardLine>,
        /// First visible body row; clamped to what fits.
        scroll: usize,
        /// Scroll the `▸` option into view over `scroll`.
        follow: bool,
    },
    /// Project-scope dropdown from the selector chip.
    ScopeDropdown {
        options: &'a [String],
        selected: usize,
        /// Picker tabs (main/archived). None for non-picker uses.
        tabs: Option<PickerTabsPaint>,
        /// Card title override (the searchable list pickers name themselves).
        title: Option<&'a str>,
        /// Search query echoed in the card title (searchable list pickers).
        query: Option<&'a str>,
        /// The assignee picker's cursor is on a person: the legend offers `ctrl+x remove`.
        removable: bool,
        /// The project title editor on the highlighted row: its draft and cursor (characters).
        editing: Option<(&'a str, usize)>,
    },
    /// The task picker: a search box with the chosen tasks pinned above the matches.
    AfterPicker(AfterPickerPaint<'a>),
    /// Inline title edit surface (accordion row on standard; full takeover on compact).
    EditTitle { draft: String, cursor_col: u16 },
    /// Full-width notes editor (standard or compact takeover).
    EditNotes {
        /// Pre-wrapped lines for the draft (label already accounted by caller).
        rows: Vec<String>,
        cursor_row: u16,
        cursor_col: u16,
    },
    /// Single-line capture painted into the two bottom chrome rows, never covering the queue.
    QuickAdd {
        input: BottomInputSlot<'a>,
        /// Where Enter saves this draft, named for the user (`desk` / project name).
        destination: String,
        recovery: bool,
        /// The list of names open over the line.
        completion: Option<super::CompletionPaint<'a>>,
    },
    /// Active-lens search, painted in the same shared footer slot as quick-add.
    Search { input: BottomInputSlot<'a> },
    /// The task page: a full-height, view-first takeover for one bound task. `focus` is
    /// `None` in view mode; field edits focus the same drafts the board form carries.
    TaskPage {
        /// The title's wrapped rows. Row 0 carries the status glyph; later rows are
        /// bare segments the painter indents under it. View mode wraps the stored
        /// title; edit mode wraps the draft.
        header_rows: Vec<String>,
        /// Dim leading identifier on a persisted task page in view mode only.
        header_identifier: Option<String>,
        /// Task the header identifier refers to, kept separate from paint text for hit testing.
        header_identifier_task: Option<Uuid>,
        /// Terminal cursor (row, col) inside `header_rows` while the title is edited.
        title_cursor: Option<(u16, u16)>,
        /// The task's status word, dim and right-aligned on the header row.
        status_word: &'static str,
        /// View mode: the wrapped notes windowed by the page scroll. Edit mode: the
        /// cursor-windowed draft rows.
        notes_rows: Vec<String>,
        /// Notes cursor (row, col) while the notes are being edited.
        notes_cursor: Option<(u16, u16)>,
        /// Wrapped note rows hidden below the window, named by the divider's tail.
        more_lines: usize,
        /// The extracted steps step views, in storage order. An inline add contributes a
        /// final transient view, while `stored_step_count` stays tied to persisted steps.
        step_views: Vec<StepView>,
        /// Persisted step count, excluding an inline unsaved add draft.
        stored_step_count: usize,
        /// Absolute index of the step cursor's row, when active. The painter turns it
        /// into the row's `▸` gutter marker.
        step_cursor: Option<usize>,
        /// Whether the trailing `+ step` control owns selection.
        step_add_selected: bool,
        /// First step index the section's window shows (the cursor's scroll window).
        step_scroll: usize,
        /// Absolute index of the step the delete verb visibly marked, when armed.
        step_marked: Option<usize>,
        /// The page's in-place add/rename step draft, if one is active.
        inline_step_editor: Option<InlineStepEditor<'a>>,
        /// The BLOCKED section ahead of the notes, its rule last. Empty unless blocked.
        block_rows: Vec<BlockPageRow>,
        /// Reply box caret: (block row, column) while the reply box is open.
        block_cursor: Option<(usize, u16)>,
        /// The PAPER TRAIL section after the steps. Empty outside view mode.
        trail_rows: Vec<BlockPageRow>,
        /// The thread field still uses the shared bottom input slot.
        bottom_input: Option<BottomInputSlot<'a>>,
        /// Footer: assignee · base · thread · scope.
        meta: String,
        /// Display offset of the assignee inside `meta`.
        meta_assignee_x: Option<u16>,
        /// Display width of the assignee inside `meta`.
        meta_assignee_width: u16,
        /// Display offset and width of the dispatch base inside `meta`.
        meta_base_x: Option<u16>,
        meta_base_width: u16,
        /// Display offset of the scope inside `meta`. The number is chrome, not a scope hit.
        meta_scope_x: u16,
        /// Display width of scope inside `meta`, carried separately so mouse geometry never
        /// parses user-controlled project names from rendered text.
        meta_scope_width: u16,
        /// Display width of the rendered Thread segment, including its separator.
        thread_slot_width: Option<u16>,
        /// Which field owns the cursor, if any (view mode: none).
        focus: Option<CaptureField>,
        scope_dropdown: Option<FormDropdown<'a>>,
    },
}

/// Paint input for the block or review card. Field text arrives raw; the painter wraps it.
#[derive(Debug, Clone)]
pub struct BlockCardPaint {
    pub title: String,
    /// The review card: done, check, next and on instead of why, on and needs.
    pub review: bool,
    pub why: String,
    pub needs: String,
    pub done: String,
    /// One check per line.
    pub checks: String,
    pub next: String,
    /// `you`, `task`, `agent` or `other`.
    pub on_kind: &'static str,
    /// The typed task number, agent or text, for `task`, `agent` and `other`.
    pub on_text: String,
    /// Focused field and its caret, counted in characters: 0 why, 1 on, 2 needs on a block
    /// card; 0 done, 1 check, 2 next, 3 on on a review card.
    pub focus: usize,
    pub cursor: usize,
    pub refusal: Option<String>,
    /// Editing an open block: Enter saves rather than blocks.
    pub edit: bool,
}

/// Footer chooser state embedded in its parent form overlay.
#[derive(Debug, Clone, Copy)]
pub struct FormDropdown<'a> {
    pub options: &'a [String],
    pub selected: usize,
    pub field: CaptureField,
    pub anchor_x: u16,
}

/// The reply box open inline under a blocked or review board row: two labelled context lines
/// (why and needs, or done and next), then the draft, then any refusal. Text arrives raw; the
/// painter wraps it.
#[derive(Debug, Clone, Copy)]
pub struct RowReplyPaint<'a> {
    pub task: Uuid,
    pub context: [Option<(&'static str, &'a str)>; 2],
    /// The empty draft's hint: `reply…`, or `feedback to @claude…`.
    pub placeholder: &'a str,
    pub(crate) draft: &'a crate::ui::edit::EditBuffer,
    /// The draft's wrap width, recorded for vertical caret movement.
    pub width: &'a std::cell::Cell<usize>,
    pub refusal: Option<&'a str>,
    /// Place the terminal cursor in the draft (the box owns input).
    pub caret: bool,
}

/// Pure paint input for one queue frame. No app-loop state machines.
#[derive(Debug, Clone)]
pub struct QueueFrameModel<'a> {
    /// Task snapshot (lookups by id; soft-deleted rows are already absent from `view`).
    pub tasks: &'a [Arc<Task>],
    /// Titled projects, stored path to title: a titled project paints its title.
    pub project_titles: &'a BTreeMap<String, String>,
    /// The project title editor on the Projects view's cursor row: its draft and cursor.
    pub project_title_edit: Option<(&'a str, usize)>,
    /// The full path of the project a title editor (row or picker) renames: the idle status
    /// row names it while the editor is open.
    pub title_edit_path: Option<&'a str>,
    /// Precomputed sections + status-line counts.
    pub view: &'a QueueView,
    /// Selected task id, if any.
    pub selection_id: Option<Uuid>,
    /// Session-only bulk selection, independent from the cursor.
    pub marked_ids: BTreeSet<Uuid>,
    /// Persistent navigation paint: the three tabs, slot 2's label, and the
    /// destination's right-side control (thread filter / View selector).
    pub nav: NavPaint,
    /// Which board surface the list paints (section titles and row attribution).
    pub surface: BoardSurface,
    /// Paint `#thread` in row labels (the surface, filter, or grouping does not already say it).
    pub thread_labels: bool,
    /// Paint the project in row labels (the surface, filter, or grouping does not already say it).
    pub show_project_meta: bool,
    /// Name the assignee on the peek's closing line (the filter or `@name` View does not
    /// already say it). Grouping by assignee drops it per section.
    pub assignee_labels: bool,
    /// `z`: rows paint without their `└─` message lines; a row that had one ends its label
    /// with [`HIDDEN_MESSAGE_MARKER`] instead.
    pub messages_hidden: bool,
    /// The projects index rows (Projects surface, Overview view). When `projects_index`
    /// is set the list paints these instead of task sections.
    pub projects: &'a [ProjectRow],
    pub projects_index: bool,
    /// The index row the cursor rests on.
    pub projects_cursor: usize,
    /// The active lens's search query used by the shared footer input and empty state.
    pub search_query: &'a str,
    /// Whether the query is pinned while normal board keys own input.
    pub search_pinned: bool,
    /// Context summary painted above a filtered or cross-project task list.
    pub summary: Option<String>,
    /// Current board lens painted on the idle status row (for example `desk` or
    /// `tsk · #release`). The projects index keeps its selected path instead.
    pub context: String,
    /// Whether `context` is a release-update notice rather than a board lens.
    pub has_update_notice: bool,
    /// The other idle context a status message swaps with `context` (the update notice
    /// or the lens context). The footer reserves the taller of the two, so a message never
    /// resizes the list.
    pub reserve_context: Option<String>,
    /// Optional status-line notice; replaces the default counts when set.
    pub status_message: Option<&'a str>,
    /// Column offset of the delete-notice `ctrl+u undo` control inside `status_message`, when
    /// the notice's own composition put one there: the caller
    /// computes this from the same composition that built `status_message` (see
    /// `board.rs`'s `notice_framed`), so the hit region is never re-derived by searching
    /// `status_message` itself, which is partly user text (the deleted task's title).
    pub status_undo_offset: Option<usize>,
    /// Display width of the exact Undo control named by `status_undo_offset`.
    pub status_undo_width: Option<usize>,
    /// Verb-bar entries (trimmed to the geometry budget at paint time).
    pub verb_items: &'a [VerbEntry<'a>],
    /// Clock for age labels (tests inject a fixed instant).
    pub now: SystemTime,
    /// Optional transient overlay (palette / help / scope dropdown).
    pub overlay: QueueOverlay<'a>,
    /// Session-only read-detail accordion/takeover target (Enter), independent of `overlay`.
    /// Standard: expands inline under the selected row. Compact: full-viewport takeover.
    /// Only painted while `overlay` is `QueueOverlay::None`.
    pub detail_open: Option<Uuid>,
    /// The reply box open under a blocked row (`r`), woven in like the peek.
    pub row_reply: Option<RowReplyPaint<'a>>,
    /// List viewport offset. Scrollbar and the last paint persist this; row click leaves it.
    pub list_scroll: usize,
    /// Nudge `list_scroll` so the selection (or its peek) stays on screen.
    pub follow_list: bool,
    /// The archived group starts collapsed (session-only).
    pub archived_collapsed: bool,
    /// The archived header row holds the selection.
    pub archived_header_selected: bool,
    /// The inbox group starts expanded (session-only).
    pub inbox_collapsed: bool,
    /// The inbox header row holds the selection.
    pub inbox_header_selected: bool,
    /// Every task row paints dim: the read-only archived focus (AC-41).
    pub rows_dim: bool,
    /// Sub-header ids of folded groups (session-only).
    pub folded_groups: BTreeSet<Uuid>,
    /// What the frame says about other machines. The default says nothing.
    pub env: EnvPaint<'a>,
    /// The list is that of all Homes. Everything else in the frame is of the one that has the cursor.
    pub all: Option<&'a AllFrame<'a>>,
}

/// The list of all Homes. Its rows are built one by one, each from the frame of its own Home: a number,
/// a name or a link means something else in every other one.
#[derive(Debug, Clone)]
pub struct AllFrame<'a> {
    pub homes: Vec<HomeFrame<'a>>,
    pub queue: &'a AllQueue,
    /// The Home with the cursor.
    pub own: Uuid,
    /// How the Homes are doing that are not as usual, as it goes behind what else the status row says.
    pub standing: String,
}

/// One Home of [`AllFrame`].
#[derive(Debug, Clone)]
pub struct HomeFrame<'a> {
    pub home: Uuid,
    /// What it is called, fit to be painted.
    pub name: &'a str,
    /// What the owner goes by there.
    pub owner: Option<String>,
    /// Its own board. No `all` in it.
    pub frame: QueueFrameModel<'a>,
}

impl HomeFrame<'_> {
    /// Do `work` with the owner's name as it is there.
    pub(super) fn scoped<T>(&self, work: impl FnOnce() -> T) -> T {
        crate::domain::with_owner_name(self.owner.clone(), work)
    }
}

/// Persistent navigation row paint: three fixed tabs plus the destination control.
#[derive(Debug, Clone)]
pub struct NavPaint {
    /// The Home whose board this is, where there are several.
    pub home: Option<HomePaint>,
    /// Which tab is active (reverse-bold).
    pub active: NavTab,
    /// Slot 2's label: the selected project's name, `name · archived` in read-only
    /// focus, or the empty-slot affordance `select project`.
    pub slot2_label: String,
    /// Whether slot 2 currently carries a project (its click opens the picker then).
    pub slot2_project: bool,
    /// Right-side control of the active destination.
    pub chip: Option<NavChipPaint>,
    /// The group and sort controls, beside the chip. The projects index sorts its projects
    /// and has no group control.
    pub layout: Option<LayoutPaint>,
}

/// The Home whose board shows, for the header.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct HomePaint {
    /// Its name, and what is not as usual about it.
    pub label: String,
    /// There is no board of it here: only its place.
    pub is_closed: bool,
}

/// The current group and sort words the header's layout controls paint.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct LayoutPaint {
    /// `None` on the projects index, which has no group control.
    pub group: Option<&'static str>,
    pub sort: &'static str,
    /// The sort a fresh board (or the projects index) starts on.
    pub default_sort: &'static str,
}

impl LayoutPaint {
    /// Ungrouped: a fresh board's grouping.
    pub fn group_is_default(&self) -> bool {
        self.group.is_none_or(|group| group == "none")
    }

    /// A fresh board's sort.
    pub fn sort_is_default(&self) -> bool {
        self.sort == self.default_sort
    }
}

/// The right-side destination control: the project board's thread filter, or the
/// projects index's View selector.
#[derive(Debug, Clone)]
pub struct NavChipPaint {
    pub label: String,
    pub kind: NavChipKind,
    /// An idle control (the unfiltered desk's `all ▾`): dropped rather than given its own
    /// row when the header's controls do not fit beside the tabs.
    pub optional: bool,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum NavChipKind {
    ThreadFilter,
    ProjectsView,
}

/// Which board surface owns the list (drives section titles and row meta).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum BoardSurface {
    Desk,
    Project,
    Projects,
    ThreadView,
}

/// A picker's tab row.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PickerTabsPaint {
    /// The project picker: which list is active and how many entries the archived one
    /// carries.
    Project {
        archived_active: bool,
        archived_count: usize,
        /// The project order's name, painted in the footer as `s sort: name A–Z`.
        sort: &'static str,
    },
    /// A filter or View picker: `threads · @assignees`, the desk's `threads · projects ·
    /// @assignees`, and `environments` last where the board has any.
    Filter {
        tabs: &'static [crate::ui::board::FilterTab],
        active: crate::ui::board::FilterTab,
    },
}

/// Logical control under a painted rectangle (rebuilt every frame).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum QueueHitTarget {
    /// One painted persistent navigation tab.
    NavTab(NavTab),
    /// The active destination's right-side control (thread filter / View selector).
    NavChip,
    /// The visible board search field.
    Search,
    /// One painted row of the projects index, indexed into `QueueView::projects`.
    ProjectRow(usize),
    /// The quick-add input row. Clicking it keeps the already-focused line focused.
    QuickAddInput,
    /// One row of the list of names over the quick-add line.
    QuickAddSuggestion(usize),
    /// The frame of that list. A click there does nothing.
    QuickAddList,
    Task(Uuid),
    /// Dim presentation-only identifier on a persisted task.
    TaskNumber(Uuid),
    /// A task in the list of all Homes. Never [`Self::Task`]: another Home may have that very id.
    HomeTask(HomeRow),
    /// Its number, there.
    HomeTaskNumber(HomeRow),
    /// The header of a sub-group of one Home, there.
    HomeGroupHeader(HomeRow),
    /// A project in the list of all Homes, by [`project_row_id`]: its place there may be another one's by the
    /// time that the button comes up.
    ///
    /// [`project_row_id`]: crate::ui::queue::project_row_id
    HomeProject(HomeRow),
    Verb(usize),
    /// The DONE section header (painted only while the drawer is open): toggles it shut,
    /// the mouse path onto the same [`BoardIntent::ToggleDoneDrawer`] `z` dispatches
    ///. There is no click to *open* the drawer: closed, it paints no header
    /// row at all, so the palette's "done drawer" command and `z` stay the only routes in.
    ///
    /// [`BoardIntent::ToggleDoneDrawer`]: crate::ui::input::BoardIntent::ToggleDoneDrawer
    Drawer,
    /// The done drawer's archived group header: a click selects it, a double-click folds or
    /// unfolds the group.
    ArchivedHeader,
    /// The ON DECK inbox group header: a click selects it, a double-click folds or unfolds
    /// the group.
    InboxHeader,
    /// A group sub-header inside a status section (its chrome row id): a click selects it,
    /// a double-click opens its board, or folds it when it opens nothing.
    GroupHeader(Uuid),
    /// The header's `group: …` control: opens the group picker.
    NavGroup,
    /// The header's `sort: …` control: opens the sort picker.
    NavSort,
    /// The header's Home, where there are several: opens the switcher.
    NavHome,
    /// One painted row of the open palette, indexed exactly as
    /// `BoardModel::visible_commands()` orders them, so a click resolves straight to that
    /// command's own intent ( residual: mapped through the model's command list, never
    /// a fixed table, the same discipline `Verb` already follows).
    Command(usize),
    /// One painted row of the open project-scope dropdown, indexed exactly as
    /// `BoardModel::project_options()` orders them.
    ProjectOption(usize),
    /// One painted row of an open searchable list picker (thread filter / View),
    /// indexed in the visible (filtered) order.
    ListPickerOption(usize),
    /// One painted tab of the project picker's tab row.
    PickerTab(crate::ui::board::PickerTab),
    /// One painted tab of the Filter / View list picker's tab row.
    ListPickerTab(crate::ui::board::FilterTab),
    /// One option line of a decision card, by its place in the card's option list.
    CleanupOption(usize),
    /// The open help card's full-frame dismiss hit. The card's own chrome and searchable
    /// body shadow it, so only a click on the visible board behind the card closes Help.
    HelpDismiss,
    /// Shared-form title row. A click focuses Title without recreating the form.
    FormTitle,
    /// One painted shared-form Notes row. Any row focuses Notes; its index keeps the hit-map
    /// tied to the cursor-windowed row the renderer actually painted.
    FormNotes(usize),
    /// Shared-form scope row. A click opens the pending scope dropdown, never cycles scope.
    FormScope,
    /// Shared-form assignee portion of the task-page footer.
    FormAssignee,
    /// Shared-form checkout portion of the task-page footer.
    FormCheckout,
    /// Shared-form `runs on` portion of the task-page footer.
    FormEnv,
    /// Shared-form dispatch base portion of the task-page footer.
    FormBase,
    /// Shared-form `after` portion of the task-page footer.
    FormAfter,
    /// Shared-form `due` portion of the task-page footer.
    FormDue,
    /// One number of the task-page footer's read-only `before T6, T7`: a click opens it.
    FooterBefore(u64),
    /// Shared-form thread portion of the task-page footer.
    FormThread,
    /// One painted steps step row on the open task page, indexed by the step's
    /// absolute position in the task's steps (storage order), whatever window
    /// scroll painted it — the same absolute-index discipline [`Command`] follows.
    /// A click moves the step cursor onto that step (AC-21): select, never toggle.
    Step(usize),
    /// The dim trailing task-page control that starts a new inline step.
    StepAdd,
    /// A closed block or review round on the PAPER TRAIL, by its index in `past_blocks`: a
    /// click selects it and expands or folds it.
    TrailRecord(usize),
    /// The PAPER TRAIL heading: a click expands or collapses the trail.
    TrailHeading,
    /// A review check on the task page's REVIEW section, by its index in the round: a click
    /// selects it and cycles it.
    PageCheck(usize),
    /// The REVIEW section's `N passed` line: a click shows or folds the passed checks.
    PassedFold,
    /// An artifact on the task page, by its index on the task: a click opens it.
    Artifact(usize),
    /// One painted option in a shared form footer dropdown, indexed into that field's choices.
    FormDropdownOption(usize),
    /// One cell of the board list's overflow scrollbar (track or thumb). The usize is the
    /// content offset that cell jumps the viewport to. Does not change selection or peek.
    ListScroll(usize),
    /// One cell of the task-page body scrollbar. The usize is the notes/steps offset.
    PageScroll(usize),
    /// The `ctrl+u undo` control inside the delete-recovery notice on the status line,
    /// positioned wherever [`paint_status_line`] actually put it -- which shifts with the
    /// deleted title's length and with whether a later message is composed after it --
    /// rather than a fixed column. Dispatches [`BoardIntent::UndoDelete`], which is what the
    /// `ctrl+u` key does on a board of this machine; only painted (and so only ever pushed) while `model.input_mode()` is
    /// `Normal`, the one mode `map_board_mouse` reads this target in.
    ///
    /// [`BoardIntent::UndoDelete`]: crate::ui::input::BoardIntent::UndoDelete
    DeleteNoticeUndo,
    /// The command surface's own painted chrome -- its `command` header row, the query
    /// row, and the gap rows between command rows -- that is *not* one of its rows. A
    /// click here is deliberately inert (it neither runs a command nor dismisses the
    /// surface), matching the pre-rewrite behavior a click on the palette's own furniture
    /// had; only a click genuinely outside the whole surface closes it.
    CommandChrome,
    /// The shared modal card's `[x]` close control (Help / Palette / project-scope
    /// picker; [`paint_modal_card`]). Dismisses whatever overlay painted it -- the same
    /// effect the surface's own Esc/close route already has.
    ModalClose,
    /// The shared modal card's own chrome -- its border, title row, and footer rule +
    /// legend -- that is neither `ModalClose` nor the caller's own body hit. A click here
    /// is deliberately inert, the same rule `CommandChrome` already applies to the
    /// palette's pre-card furniture.
    ModalChrome,
}

/// One hit-testable region produced beside the paint.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct QueueHit {
    pub target: QueueHitTarget,
    pub area: Rect,
}

/// The part of a painted frame that scrolls: its screen rows, and the content row the first of
/// them shows.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct ScrolledRows {
    pub area: Rect,
    pub first: usize,
}

/// Where a painted row sits in its surface: a row above or below the scrolling part, by screen
/// row, or a row of the scrolling content, by its place in it. A content row keeps its place
/// while the view scrolls. Ordered top to bottom.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
pub enum RowPlace {
    Above(u16),
    Scrolled(usize),
    Below(u16),
}

/// Fresh mouse hit-map for one frame (never reused across resize).
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct QueueHitMap {
    pub regions: Vec<QueueHit>,
    /// Rects the painters declared as copyable content (task rows, page title,
    /// notes, steps, drawer body, options). Text selection copies only cells
    /// inside these, so chrome — scrollbars, borders, verb bars, dividers — is
    /// excluded by construction.
    ///
    /// On a wide board only the focused column's are here: a drag never leaves it.
    pub copyable: Vec<Rect>,
    /// The scrolling rows of the surface a drag selects on.
    pub scrolled: Option<ScrolledRows>,
    /// Furthest help-card scroll the painted frame could show, when the card was up.
    /// The reducer clamps with it so the offset never runs past the last page.
    pub help_max_scroll: Option<usize>,
    /// Furthest cleanup-card scroll the painted frame could show, when the card was up.
    pub cleanup_max_scroll: Option<usize>,
    /// Where the cleanup card's option lines sit among its scrollable rows, when it was up.
    pub cleanup_layout: Option<CleanupLayout>,
    /// Footer rectangle recorded by the painter, including any rows reserved for a bottom
    /// input. Mouse routing uses this instead of reconstructing a footer height.
    pub footer: Option<Rect>,
}

impl QueueHitMap {
    pub(super) fn push(&mut self, target: QueueHitTarget, area: Rect) {
        if area.width > 0 && area.height > 0 {
            self.regions.push(QueueHit { target, area });
        }
    }

    /// Declare a rect as copyable content, beside the paint that drew it.
    pub fn push_copyable(&mut self, area: Rect) {
        if area.width > 0 && area.height > 0 {
            self.copyable.push(area);
        }
    }

    /// Where screen row `y` sits in the surface.
    pub fn place_of(&self, y: u16) -> RowPlace {
        match self.scrolled {
            Some(rows) if y >= rows.area.bottom() => RowPlace::Below(y),
            Some(rows) if y >= rows.area.y => {
                RowPlace::Scrolled(rows.first + usize::from(y - rows.area.y))
            }
            _ => RowPlace::Above(y),
        }
    }

    pub(super) fn translate_and_clip(&mut self, area: Rect) {
        for hit in &mut self.regions {
            hit.area = local_rect(area, hit.area);
        }
        self.regions
            .retain(|hit| hit.area.width > 0 && hit.area.height > 0);
        for copyable in &mut self.copyable {
            *copyable = local_rect(area, *copyable);
        }
        self.copyable
            .retain(|copyable| copyable.width > 0 && copyable.height > 0);
        if let Some(rows) = &mut self.scrolled {
            rows.area = local_rect(area, rows.area);
        }
        if let Some(footer) = self.footer {
            let footer = local_rect(area, footer);
            self.footer = (footer.width > 0 && footer.height > 0).then_some(footer);
        }
    }
}

pub(super) fn clipped_area(area: Rect, frame: Rect) -> Rect {
    let x = area.x.max(frame.x);
    let y = area.y.max(frame.y);
    let right = u32::from(area.x)
        .saturating_add(u32::from(area.width))
        .min(u32::from(frame.x).saturating_add(u32::from(frame.width)));
    let bottom = u32::from(area.y)
        .saturating_add(u32::from(area.height))
        .min(u32::from(frame.y).saturating_add(u32::from(frame.height)));
    Rect::new(
        x,
        y,
        u16::try_from(right.saturating_sub(u32::from(x))).unwrap_or(0),
        u16::try_from(bottom.saturating_sub(u32::from(y))).unwrap_or(0),
    )
}

pub(super) fn local_rect(area: Rect, local: Rect) -> Rect {
    let x = local.x.min(area.width);
    let y = local.y.min(area.height);
    Rect::new(
        area.x.saturating_add(x),
        area.y.saturating_add(y),
        local.width.min(area.width.saturating_sub(x)),
        local.height.min(area.height.saturating_sub(y)),
    )
}
