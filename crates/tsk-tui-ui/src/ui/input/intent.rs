//! Capture and board input intents, legends, and repeat rules.

use crate::domain::HumanStatus;

use crate::ui::board::PickerTab;
use crate::ui::capture::{CaptureField, CaptureScopeChoice};

/// Capture-mode primary actions reachable by keyboard.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum PrimaryCaptureAction {
    SaveCapture,
    CancelCapture,
    /// Title/notes typing and field focus (Tab).
    EditField,
    ChangeScope,
}

/// Every capture primary action (for table coverage tests).
pub const PRIMARY_CAPTURE_ACTIONS: &[PrimaryCaptureAction] = &[
    PrimaryCaptureAction::SaveCapture,
    PrimaryCaptureAction::CancelCapture,
    PrimaryCaptureAction::EditField,
    PrimaryCaptureAction::ChangeScope,
];

/// Intents produced by the capture key map and mouse map.
///
/// Not `Copy`: [`CaptureIntent::InsertText`] carries a pasted run, so one typed intent
/// stays the single route into the editor rather than a side channel beside it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum CaptureIntent {
    Insert(char),
    /// Insert a pasted run at the cursor.
    InsertText(String),
    /// Split the focused draft at the cursor.
    InsertLineBreak,
    Backspace,
    /// Remove the character at the cursor.
    DeleteForward,
    /// One character toward the start / end of the draft.
    MoveLeft,
    MoveRight,
    /// One WRAPPED row up / down in the multiline Notes draft.
    MoveUp,
    MoveDown,
    /// Either end of the cursor's own line.
    MoveLineStart,
    MoveLineEnd,
    /// Start of the previous word / end of the next word, as macOS Option+arrow moves.
    MoveWordLeft,
    MoveWordRight,
    FocusNext,
    FocusPrev,
    /// Direct field focus (mouse click on field row).
    FocusField(CaptureField),
    /// Cycle Global ↔ this_repo project scope.
    CycleScope,
    /// Choose one explicit scope control: This project / Global / Other….
    SelectScope(CaptureScopeChoice),
    /// Begin typing an arbitrary project path when scope is focused.
    BeginScopePathEdit,
    Save,
    Cancel,
    /// Retry the exact submitted draft after a persistence failure.
    RetrySave,
    /// Abandon the submitted draft and restore the pre-create baseline.
    CancelSave,
}

/// Bottom chrome: compact key legend for capture form.
pub const CAPTURE_HELP_LINE: &str =
    "tab fields · 1–3 scope · 3 other path · enter save · esc cancel";
/// Bottom chrome while Notes has focus: Enter opens a line there, so both save encodings stay
/// visible. Alt+Enter works when a legacy terminal cannot distinguish modified Enter keys.
pub const CAPTURE_NOTES_HELP_LINE: &str =
    "tab fields · ctrl+enter / alt+enter save · enter newline · esc cancel";
/// Compact legend shown while a Capture save is unresolved.
pub const CAPTURE_SAVE_RECOVERY_HELP_LINE: &str = "r retry · c cancel";

/// Direction in which a mark-extension gesture moves the task cursor.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum MarkDirection {
    Up,
    Down,
}

/// What a click on a row of the list of all Homes asks for. The row is named with its Home, as another
/// one may have a task with the same number and id, and rows move while others work on them.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum HomePress {
    /// Select it, or open it with a second click.
    Select,
    /// The same, beside the list.
    Focus,
    /// Mark it.
    Mark,
    /// Copy its number.
    CopyNumber,
    /// Select it, with a new task open in the line below: that goes first.
    LeaveQuickAdd,
    /// It is the header of a group.
    Header,
}

/// Intents produced by the board key map and mouse map.
///
/// Not `Copy`: [`BoardIntent::EditInsertText`] carries a pasted run, so one typed intent
/// stays the single route into the editor rather than a side channel beside it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum BoardIntent {
    Quit,
    SelectNext,
    SelectPrev,
    /// Enter or leave the session-only task marking mode.
    ToggleMarkMode,
    /// Toggle the cursor task in the session-only marked set.
    MarkToggle,
    /// Move the cursor to one clicked row and toggle its mark.
    MarkToggleAt(usize),
    /// Mark the cursor task, then move the cursor one visible row.
    MarkExtend(MarkDirection),
    /// Clear every session-only mark.
    MarkClear,
    /// Select visible list row by index (mouse row click).
    SelectIndex(usize),
    /// Select a wide board row and show its task beside the board; double-click opens full.
    FocusBoardAndSelectIndex(usize),
    /// Copy the presentation-only `T<number>` identifier for one persisted task.
    CopyTaskNumber(uuid::Uuid),
    /// Jump the list viewport to a content offset without changing selection or peek
    /// (list scrollbar track click / thumb drag).
    ListScrollTo(usize),
    /// Jump the task-page body to a content offset (page scrollbar track click / drag).
    PageScrollTo(usize),
    SetStatus(HumanStatus),
    Complete,
    Reopen,
    SoftDelete,
    Undo,
    BeginEditTitle,
    BeginEditNotes,
    /// Open the same bound task form as `e`, focused on Scope (palette Change scope).
    BeginEditScope,
    /// Open the common branch picker for the selected task, marked set, or Base field.
    OpenBasePicker,
    /// Choose where the agent of the selected or marked tasks works, or of the Checkout field.
    OpenCheckoutPicker,
    /// Choose the machine the selected or marked tasks run on (`e`).
    OpenEnvPicker,
    /// Open the task picker for what the selected task, marked set, or After field runs after
    /// (palette **set after…**, the page's After field).
    OpenAfterPicker,
    /// A click on one number of the task page footer's `before T6, T7`: open that task's page.
    OpenBeforeTask(u64),
    /// Open the waiting-on picker for who the open block or review waits on: the page's task
    /// (`Enter` on its top line), or the selected task or marked set (palette **set waiting
    /// on…**).
    OpenOnPicker,
    /// Palette **chain in order**: each marked task runs after the one marked before it.
    ChainAfter,
    /// Open the steps section's one-line editor empty to add an step (page `a`). With a
    /// stored step selected the row opens directly below it.
    BeginAddStep,
    /// A click on the trailing `+ step` row: open the add row at the end of the list.
    BeginAppendStep,
    /// Move focus through the shared capture/task form fields.
    FormFocusNext,
    FormFocusPrev,
    /// Focus one painted field of the already-open shared form (mouse).
    FocusFormField(CaptureField),
    /// Focus a text field at a painted wrapped row and display-cell column.
    FocusFormCursor(CaptureField, usize, usize),
    /// Enter or a second click opens or closes the selected task-page Thread text editor.
    /// It never commits or leaves the enclosing task edit session.
    ToggleThreadEditing,
    /// The same for the selected task-page Due text editor.
    ToggleDueEditing,
    /// Cycle the shared form's chosen task scope directly from its Scope field.
    FormCycleScope,
    /// Cycle the shared form's assignee choices, or confirm the current choice.
    FormAssigneeNext,
    FormAssigneePrev,
    /// Open a shared form footer dropdown, move its pending selection, apply it,
    /// or return to the parent form without applying it.
    OpenFormDropdown(CaptureField),
    FormDropdownNext,
    FormDropdownPrev,
    ConfirmFormDropdown,
    CancelFormDropdown,
    /// Choose a form dropdown option by its painted source index, apply only its parent
    /// draft, and return to that form (mouse).
    SelectFormDropdownOption(usize),
    EditInsert(char),
    /// Insert a pasted run at the cursor.
    EditInsertText(String),
    /// Split the draft at the cursor.
    EditInsertLineBreak,
    EditBackspace,
    /// Remove the character at the cursor.
    EditDeleteForward,
    /// One character toward the start / end of the draft.
    EditMoveLeft,
    EditMoveRight,
    EditMoveUp,
    EditMoveDown,
    /// Either end of the cursor's own line.
    EditMoveLineStart,
    EditMoveLineEnd,
    /// Start of the previous word / end of the next word, as macOS Option+arrow moves.
    EditMoveWordLeft,
    EditMoveWordRight,
    /// Remove the word before / after the cursor, never across a line break.
    EditDeleteWordLeft,
    EditDeleteWordRight,
    /// Remove to the start / end of the cursor's line, or the break there (joining lines).
    EditDeleteToLineStart,
    EditDeleteToLineEnd,
    ConfirmEdit,
    /// Shift+Enter in the inline step editor: save and continue. Add mode reopens the
    /// empty next row, while rename mode downgrades to a plain save-and-close (decided by
    /// the reducer from the editor's own mode).
    ConfirmEditNext,
    CancelEdit,
    /// Ctrl+J in a form where Shift+Enter saves. A terminal bound to send a bare line feed
    /// for Shift+Enter (Ghostty `shift+enter=text:\n`) delivers it as Ctrl+J; the reducer
    /// only hints at the binding, since Ctrl+J is too ambiguous to treat as a save.
    ShiftEnterAsCtrlJ,
    /// Status-row quick-add edits and actions.
    QuickAddInsert(char),
    QuickAddInsertText(String),
    QuickAddBackspace,
    QuickAddDeleteForward,
    QuickAddMoveLeft,
    QuickAddMoveRight,
    QuickAddMoveLineStart,
    QuickAddMoveLineEnd,
    QuickAddMoveWordLeft,
    QuickAddMoveWordRight,
    QuickAddDeleteWordLeft,
    QuickAddDeleteWordRight,
    QuickAddDeleteToLineStart,
    QuickAddDeleteToLineEnd,
    QuickAddSave,
    QuickAddSaveNext,
    /// Move the cursor of the list of names over the line. Nothing without one.
    QuickAddCompleteNext,
    QuickAddCompletePrev,
    /// A click on a row of that list: put its name into the line.
    QuickAddCompleteAt(usize),
    ExpandQuickAdd,
    CancelQuickAdd,
    /// A click outside the line while its list of names is open: discard the draft, as such a
    /// click does without one.
    QuickAddDiscard,
    /// A list click while quick-add is open discards the draft, then selects its row.
    QuickAddSelectIndex(usize),
    OpenCapture,
    /// Open the session project selector for the Projects lens (`P` or the chip).
    OpenProjectSelector,
    /// Move the project selector's option.
    ProjectPickerNext,
    ProjectPickerPrev,
    /// Adopt the highlighted project for this board session only.
    ConfirmProjectChoice,
    /// Close the project selector without changing the selection.
    CancelProjectPicker,
    /// Open the inline title editor on the selected project row (`ctrl+e` in the picker or
    /// the Projects view, or the palette's **set project title…** on a project tab).
    BeginEditProjectTitle,
    /// Save the open project title editor's draft (`Enter`).
    ConfirmProjectTitle,
    /// Close the open project title editor without saving (`Esc`).
    CancelProjectTitle,
    /// Select project selector option by index and adopt it in one step (mouse click on a
    /// dropdown row;,,). The mouse-only counterpart of `SelectIndex` for
    /// the task list: it runs the same effect `ConfirmProjectChoice` does after enough
    /// `ProjectPickerNext`/`ProjectPickerPrev` presses reached this option.
    SelectProjectOption(usize),
    /// Switch to a persistent navigation tab (`1` desk · `2` selected project · `3`
    /// projects). Tab 2 with no project opens the picker instead.
    SelectNavTab(crate::ui::queue::NavTab),
    /// Open the project board's searchable thread filter picker (bare `t`).
    OpenThreadFilterPicker,
    /// Open the projects index's searchable View picker (bare `v`).
    OpenProjectsViewPicker,
    /// Open the assignee picker over the selected task, the marked set, or the open task
    /// page (bare `@`, the page's footer assignee, palette **set assignee**).
    OpenAssigneePicker,
    /// `ctrl+x` in the assignee picker: remove the person name under the cursor from the list.
    RemoveAssigneeName,
    /// `ctrl+u` in the assignee picker: put back the name `ctrl+x` just removed.
    ListPickerUndo,
    /// Focus the active board lens's search field (`/` or a click).
    FocusSearch,
    /// Pin the live query and return input to normal board keys.
    PinSearch,
    /// Move the open list picker's selection.
    ListPickerNext,
    ListPickerPrev,
    /// List picker `Tab` / `shift+Tab`: step through a tabbed picker's tabs (the desk
    /// filter's three, the Filter / View picker's `threads · @assignees`); a picker without
    /// tabs moves its selection instead.
    ListPickerTabNext,
    ListPickerTabPrev,
    /// Mouse route onto the Filter / View picker's painted tab row.
    SelectListPickerTab(crate::ui::board::FilterTab),
    /// Apply the highlighted list-picker option.
    ConfirmListPicker,
    /// Close the list picker without applying anything.
    CancelListPicker,
    /// Choose a visible list-picker row by index and apply it in one step (mouse).
    SelectListOption(usize),
    /// Type into the open list picker's search query.
    ListPickerQueryInsert(char),
    /// Paste into the open list picker's search query.
    ListPickerQueryInsertText(String),
    ListPickerQueryBackspace,
    ListPickerQueryDeleteWord,
    /// Task picker `Enter`: pin the highlighted match, or unpin the highlighted pinned task.
    AfterPickerPin,
    /// Task picker `ctrl+x`: unpin every task.
    AfterPickerClear,
    /// Type into the active lens's search.
    SearchQueryInsert(char),
    /// Paste into the active lens's search.
    SearchQueryInsertText(String),
    SearchQueryBackspace,
    SearchQueryDeleteWord,
    /// Mouse route onto a projects index row: select it and open its project in slot 2.
    SelectProjectRow(usize),
    /// Move the task page's step cursor onto one steps step by its painted absolute
    /// index (mouse click on an step row; AC-21). A click selects — it never toggles the
    /// step, opens the editor, or arms the delete mark; no key produces it.
    SelectStep(usize),
    /// Retry the exact failed board persistence state.
    RetrySave,
    /// Restore the last persisted board state and abandon the failed mutation.
    CancelSave,
    /// Open the searchable command palette (`:`).
    OpenCommandPalette,
    /// Move the command-surface selection.
    CommandNext,
    CommandPrev,
    /// Invoke the selected command through its existing intent route.
    ConfirmCommand,
    /// Select command-surface row by index and confirm it in one step (mouse click on a
    /// palette/action-sheet row; G-7,,,). The mouse-only counterpart of
    /// `SelectIndex` for the task list and `SelectProjectOption` for the project dropdown:
    /// `map_board_mouse` takes `&BoardModel`, so a click cannot set `command_selected` itself,
    /// and a click names a row directly rather than stepping `CommandNext`/`CommandPrev` to it
    /// first. Resolved by `resolve_board_command` exactly the way `ConfirmCommand` is, so a
    /// click tears the surface down the same way Enter does rather than bypassing that
    /// teardown to hand back the row's intent directly.
    SelectCommand(usize),
    /// Close the open action sheet or palette without any domain action.
    CloseCommandSurface,
    /// Narrow the palette query.
    CommandQueryInsert(char),
    /// Narrow the palette query by a pasted run.
    ///
    /// The query is one search line, so the reducer folds each pasted break to a space.
    CommandQueryInsertText(String),
    CommandQueryBackspace,
    CommandQueryDeleteWord,
    /// `ctrl+s` — start. An assigned task that was never dispatched dispatches; a dispatched
    /// task whose agent is gone asks before relaunching; a marked set where any start would
    /// launch opens the bulk start card.
    PrimaryVerb,
    /// Palette-only explicit relaunch of an existing dispatch.
    DispatchAgain,
    /// Palette-only: sign the launch of the selected task on another machine, as it is now.
    ApproveLaunch,
    /// Task page `ctrl+w` on an open review round: launch the waiting-on agent profile as an
    /// independent reviewer in the task's worktree.
    LaunchReviewer,
    /// Cleanup modal choices. y removes safely, n completes only, Esc cancels both.
    ConfirmCleanup,
    KeepCleanup,
    CancelCleanup,
    /// Cleanup card `m`, offered when a listed task has an open pull request into its base:
    /// merge it with gh first, then done and clean up as `y` does.
    MergeCleanup,
    /// Start card choices: y launches every eligible task (or relaunches the gone agent) and
    /// starts the rest, Esc changes nothing.
    ConfirmDispatch,
    CancelDispatch,
    /// Relaunch card `n`: start the task without relaunching its agent.
    StartWithoutRelaunch,
    /// Scroll a decision card (cleanup or start) whose rows outgrow the frame.
    CleanupScrollUp,
    CleanupScrollDown,
    /// Decision card `↑`/`↓`: move the option cursor, stopping at the ends.
    CleanupSelectUp,
    CleanupSelectDown,
    /// Decision card `Enter`: run the option under the cursor.
    CleanupRunSelected,
    /// A click on a decision card's option line (its index): select it, or run it on a double
    /// click.
    CleanupClickOption(usize),
    /// `ctrl+b` — block with the block card, or unblock a blocked task to ready.
    ToggleBlock,
    /// Block card: Enter blocks (or saves an edit), Esc cancels, Tab/Shift+Tab move fields.
    BlockCardConfirm,
    BlockCardCancel,
    BlockCardNextField,
    BlockCardPrevField,
    /// Block card `←`/`→`: cycle the on choice on that field, move the caret elsewhere.
    BlockCardLeft,
    BlockCardRight,
    /// Review card `shift+enter` in the check field: start the next check.
    BlockCardNewline,
    /// Task page `Enter` on a review check: cycle it open → passed → failed.
    CycleCheck,
    /// Task page `Enter` on the `N passed` line: unfold or fold the passed checks.
    TogglePassedChecks,
    /// A click on a review check on the task page: select it and cycle it.
    ClickCheck(usize),
    /// A click on the task page's `N passed` line: select it and unfold or fold the checks.
    ClickPassedFold,
    /// Task page `g`, or `Enter` on (a click on) the PAPER TRAIL heading: expand or collapse it.
    ToggleTrail,
    /// Task page `Enter` on a closed block or review round on the PAPER TRAIL (`None`), or a
    /// click on one (its `past_blocks` index): expand it in place or fold it.
    ToggleTrailRecord(Option<usize>),
    /// Task page `o`: open the selected artifact with the system opener.
    OpenArtifact,
    /// A click on an artifact row on the task page, by its index on the task: select and open it.
    OpenArtifactAt(usize),
    /// Task page `r`: open the reply box under the last reply of the open block.
    BeginReply,
    /// Task page `Enter` on a block option: open the reply box prefilled with it.
    ReplyWithOption,
    /// Task page `1`…`9` on a blocked page: open the reply box prefilled with that option.
    PickOption(usize),
    /// Task page `ctrl+s` with the BLOCKED or REVIEW section showing: what the reply box's
    /// `ctrl+s` does with an empty box (unblock, or send the review back). Resolved at the
    /// keyboard boundary; the application boundary opens the box and saves it.
    PageReplyUnblock,
    /// Reply box `shift+enter`: store the reply.
    ReplySave,
    /// Reply box `ctrl+s`: store the reply and unblock the task to ready.
    ReplySaveUnblock,
    /// The application boundary's form of `ReplySaveUnblock` when the task's agent is still
    /// running: store the reply and start the task instead of making it ready. No key maps here.
    ReplySaveStart,
    /// The application boundary's form of a review's `ctrl+s` when a dispatch or relaunch
    /// starts the task after this save: store any feedback (an empty box needs a failed check)
    /// and leave the status to the launch. No key maps here.
    ReplySaveBeforeLaunch,
    /// Feedback box `ctrl+d` on a review: store any feedback and approve (done).
    ReplyApprove,
    /// The application boundary's form of `ReplyApprove` once the feedback is stored and no
    /// cleanup card applies: complete this one task. No key maps here.
    ApproveReview(uuid::Uuid),
    /// `ctrl+r` — put work up for review with the review card, or return a review to ready.
    ToggleReview,
    /// Help card: edit its focused search query or scroll the filtered key list.
    HelpQueryInsert(char),
    HelpQueryInsertText(String),
    HelpQueryBackspace,
    HelpQueryDeleteWord,
    HelpScrollUp,
    HelpScrollDown,
    /// Explicit mouse dismissal closes Help immediately, even with a nonempty query.
    CloseHelp,
    /// `Enter` on a stored task-page step: flip it between done and ready.
    ToggleStep,
    /// `alt+↑` on a selected task-page step: move it one place up (palette `move step up`).
    MoveStepUp,
    /// `alt+↓` on a selected task-page step: move it one place down.
    MoveStepDown,
    /// `Enter` opens the selected task as a full-page view in single-pane presentation.
    OpenTaskPage,
    /// `→` at wide widths: move the stage slider one step towards the task (0 → A → G → F).
    StageRight,
    /// `←` at wide widths: move the stage slider one step towards the board (F → G → A → 0).
    StageLeft,
    /// `→` / `l` — expand the selected row's inline peek (notes preview under the row).
    PeekDetail,
    /// `←` / `h` — collapse the inline peek when one is open; a no-op otherwise.
    CollapseDetail,
    /// Task page view mode: scroll the notes body one wrapped row up.
    PageScrollUp,
    /// Task page view mode: scroll the notes body one wrapped row down.
    PageScrollDown,
    /// Mouse-wheel scrolling is content-only: it never enters step-cursor navigation
    /// when the shared page body has reached an edge.
    PageWheelScrollUp,
    PageWheelScrollDown,
    /// `z` — open/close the done drawer. Reducer lands in.
    ToggleDoneDrawer,
    /// `ctrl+f` — the file verb: toggle the task's archived flag (picker: archive/
    /// unarchive the selected project). Archiving or restoring tasks records one undo entry;
    /// a project archive from the picker has none.
    File,
    /// Picker `Tab` / `←` / `→`: flip the project selector between its main and
    /// archived tabs. Reducer lands in.
    ProjectPickerSwitchTab,
    /// Picker bare `s`: step both project lists to the next order (name A–Z, name Z–A, newest
    /// first, oldest first).
    ProjectPickerCycleSort,
    /// Palette: open the sync card on the change that Home did not take.
    OpenSyncCard,
    /// Sync card: make the change on what Home has now.
    SyncKeepMine,
    /// Sync card: leave it as Home has it, and drop the change.
    SyncKeepHome,
    /// Sync card: decide later.
    CloseSyncCard,
    /// Copy what was typed on a board that closed.
    CopyTyped,
    /// Discard what was typed on a board that closed.
    DiscardTyped,
    /// Launch card: unarchive the archived project the default pointed at.
    LaunchUnarchive,
    /// Launch card: keep the project archived; quick-add goes to the desk this session.
    LaunchKeepArchived,
    /// Mouse route onto the picker's painted tab row.
    SelectPickerTab(PickerTab),
    /// Expand/collapse the done drawer's archived group and select its header. No key or
    /// click produces it (the mouse double-clicks through [`BoardIntent::ClickHeader`]);
    /// tests use it to open the group in one step. Session-only.
    ToggleArchivedGroup,
    /// Expand/collapse the ON DECK inbox group and select its header. Like
    /// [`BoardIntent::ToggleArchivedGroup`], a test fixture shortcut.
    ToggleInboxGroup,
    /// `?` — open the help card. Surface wiring lands in.
    OpenHelp,
    /// `Esc` — layered close. Full layer order lands in.
    CloseLayer,
    /// `g` — open the group-by picker (none · project · thread).
    OpenGroupPicker,
    /// `s` — open the sort-by picker (recent · project · thread · title).
    OpenSortPicker,
    /// `H` — choose the Home whose board shows, where there are several.
    OpenHomePicker,
    /// A click on a row of the list of all Homes.
    PressHomeRow(crate::ui::queue::HomeRow, HomePress),
    /// A click on a project of a Home on that list, by its row id there.
    PressHomeProject(crate::ui::queue::HomeRow),
    /// A click on the undo of a delete notice on one board. It is `ctrl+u`, but on the board of another machine
    /// it is for that delete alone.
    UndoDelete,
    /// A click on the undo of a delete notice on that list, which is about this Home and no other.
    UndoDeleteIn(uuid::Uuid),
    /// Put the cursor on this row of the board, if it is there.
    GoToRow(uuid::Uuid),
    /// Palette on the list of all Homes: open the sync card of this one.
    OpenSyncCardOf(uuid::Uuid),
    /// `f` — fold / unfold the group the cursor is in (a sub-group, the inbox, or archived).
    FoldGroup,
    /// `F` — fold every group in view, or unfold them all when all are folded.
    FoldAllGroups,
    /// `z` — hide or show every board row's `└─` message line. Session-only.
    ToggleMessages,
    /// A click on a fold header (a group sub-header, the inbox, or archived) selects it. A
    /// second click inside the double-click window opens what the header names, or folds or
    /// unfolds it when it opens nothing.
    ClickHeader(uuid::Uuid),
    /// `←` / `h` on an unfolded fold header (a sub-group, the inbox, or archived): fold it.
    FoldHeader,
    /// `→` / `l` on a folded fold header: unfold it.
    UnfoldHeader,
    /// Open a group sub-header's board on the outer board: a preview seat's Enter or
    /// double-click on a sub-header, handed out because only the outer board can switch
    /// views. (Enter itself arrives as `OpenTaskPage`.)
    OpenGroupTarget(crate::ui::queue::GroupTarget),
    /// Tabbed list picker `←` / `→`: step to the previous (`false`) or next (`true`) tab.
    /// The desk filter cycles `threads · projects · @assignees`; two-tab pickers flip.
    SwitchListPickerTab(bool),
}

/// Compact legend shown while the action sheet or command palette is open.
pub const COMMAND_SURFACE_HELP_LINE: &str = "↑↓ select · type to filter · enter run · esc close";
/// Compact legend shown while the help card is open.
pub const HELP_SURFACE_HELP_LINE: &str = "type search · ↑↓ scroll · esc clear / close";
/// Compact legend shown while a failed board save is unresolved.
pub const LAUNCH_CARD_HELP_LINE: &str = "y unarchive · n keep archived";
pub const SAVE_RECOVERY_HELP_LINE: &str = "↑↓ · r retry · c cancel";
/// Compact legend while the active board search field owns input.
pub const SEARCH_HELP_LINE: &str = "/ search · type · enter pin · esc clear";

/// Whether a held key's repeat may fire `intent` again. Only moving, scrolling and text
/// editing repeat; every verb, confirm, open, close and quit fires once per press. Anything
/// not listed here does not repeat.
pub fn intent_repeats(intent: &BoardIntent) -> bool {
    use BoardIntent as I;
    matches!(
        intent,
        I::SelectNext
            | I::SelectPrev
            | I::MarkExtend(_)
            | I::FormFocusNext
            | I::FormFocusPrev
            | I::FormDropdownNext
            | I::FormDropdownPrev
            | I::EditInsert(_)
            | I::EditInsertLineBreak
            | I::EditBackspace
            | I::EditDeleteForward
            | I::EditMoveLeft
            | I::EditMoveRight
            | I::EditMoveUp
            | I::EditMoveDown
            | I::EditMoveLineStart
            | I::EditMoveLineEnd
            | I::EditMoveWordLeft
            | I::EditMoveWordRight
            | I::EditDeleteWordLeft
            | I::EditDeleteWordRight
            | I::EditDeleteToLineStart
            | I::EditDeleteToLineEnd
            | I::QuickAddInsert(_)
            | I::QuickAddBackspace
            | I::QuickAddDeleteForward
            | I::QuickAddMoveLeft
            | I::QuickAddMoveRight
            | I::QuickAddMoveLineStart
            | I::QuickAddMoveLineEnd
            | I::QuickAddMoveWordLeft
            | I::QuickAddMoveWordRight
            | I::QuickAddDeleteWordLeft
            | I::QuickAddDeleteWordRight
            | I::QuickAddDeleteToLineStart
            | I::QuickAddDeleteToLineEnd
            | I::QuickAddCompleteNext
            | I::QuickAddCompletePrev
            | I::ProjectPickerNext
            | I::ProjectPickerPrev
            | I::ListPickerNext
            | I::ListPickerPrev
            | I::ListPickerQueryInsert(_)
            | I::ListPickerQueryBackspace
            | I::ListPickerQueryDeleteWord
            | I::SearchQueryInsert(_)
            | I::SearchQueryBackspace
            | I::SearchQueryDeleteWord
            | I::CommandNext
            | I::CommandPrev
            | I::CommandQueryInsert(_)
            | I::CommandQueryBackspace
            | I::CommandQueryDeleteWord
            | I::HelpQueryInsert(_)
            | I::HelpQueryBackspace
            | I::HelpQueryDeleteWord
            | I::HelpScrollUp
            | I::HelpScrollDown
            | I::CleanupScrollUp
            | I::CleanupScrollDown
            | I::CleanupSelectUp
            | I::CleanupSelectDown
            | I::PageScrollUp
            | I::PageScrollDown
    )
}
