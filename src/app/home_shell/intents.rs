//! Who does what is asked for on the list of all Homes. Every intent is named here, so that a new one does
//! not reach a board before somebody said whose it is.

use uuid::Uuid;

use crate::ui::input::{BoardIntent, HomePress, MarkDirection};
use crate::ui::queue::HomeRow;

/// Said for what looks through one Home's projects, threads or people.
const OF_ONE_HOME: &str = "a filter is for one Home · shift+H goes to it";

/// Who does it.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum For {
    /// The cursor goes to the next row of the list, whoever has it.
    Next,
    Prev,
    /// The row that was clicked, and the board it is on.
    Row(HomeRow, HomePress),
    /// The header of the inbox or of the archived tasks, which is one for all Homes.
    Header(Uuid),
    /// The project that was clicked, by its row id in its Home.
    Project(HomeRow),
    /// The Home with the marked tasks, else the one with the cursor.
    Marked,
    /// The Home with the cursor, for the task there.
    Task,
    /// Marking, which stays in one Home.
    Mark(Marking),
    /// The Home where something was done last that can be taken back.
    Undo,
    /// This Home, where what a notice names was deleted, or the one with the cursor. Never another one.
    UndoDelete(Option<Uuid>),
    /// The Home that a new task is for, which may have to be asked first.
    Add,
    /// The Home that did not take a change.
    Conflict(Uuid),
    /// Every Home folds its groups.
    Folds,
    /// The projects of all Homes.
    Projects,
    /// The board with the cursor. Whatever that changes of how the list is looked at holds for all.
    Here,
    /// Nobody, and why.
    Nobody(&'static str),
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum Marking {
    Mode,
    Toggle,
    Extend(MarkDirection),
}

/// Who `intent` is for while the list of all Homes has the keys.
#[deny(clippy::wildcard_enum_match_arm)]
pub(super) fn on_list(intent: &BoardIntent) -> For {
    use BoardIntent as I;
    match intent {
        I::SelectNext => For::Next,
        I::SelectPrev => For::Prev,
        I::PressHomeRow(row, press) => For::Row(*row, *press),
        I::PressHomeProject(project) => For::Project(*project),
        I::ClickHeader(id) => For::Header(*id),
        I::ToggleMarkMode => For::Mark(Marking::Mode),
        I::MarkToggle => For::Mark(Marking::Toggle),
        I::MarkExtend(direction) => For::Mark(Marking::Extend(*direction)),
        I::Undo => For::Undo,
        I::UndoDeleteIn(home) => For::UndoDelete(Some(*home)),
        I::UndoDelete => For::UndoDelete(None),
        I::OpenCapture => For::Add,
        I::OpenSyncCardOf(home) => For::Conflict(*home),
        I::FoldAllGroups => For::Folds,
        // There is no project of all of them.
        I::SelectNavTab(crate::ui::queue::NavTab::ProjectBoard) | I::OpenProjectSelector => {
            For::Projects
        }
        I::OpenThreadFilterPicker | I::OpenProjectsViewPicker => For::Nobody(OF_ONE_HOME),

        // What a marked set can be asked for as well.
        I::SetStatus(_)
        | I::Complete
        | I::Reopen
        | I::SoftDelete
        | I::PrimaryVerb
        | I::ToggleBlock
        | I::ToggleReview
        | I::File
        | I::OpenAssigneePicker
        | I::OpenBasePicker
        | I::OpenCheckoutPicker
        | I::OpenEnvPicker
        | I::OpenAfterPicker
        | I::OpenOnPicker
        | I::ChainAfter => For::Marked,

        // What is for the task under the cursor alone, and for the page or the card of one.
        I::BeginEditTitle
        | I::BeginEditNotes
        | I::BeginEditScope
        | I::OpenBeforeTask(_)
        | I::BeginAddStep
        | I::BeginAppendStep
        | I::CopyTaskNumber(_)
        | I::DispatchAgain
        | I::ApproveLaunch
        | I::LaunchReviewer
        | I::CycleCheck
        | I::TogglePassedChecks
        | I::ClickCheck(_)
        | I::ClickPassedFold
        | I::ToggleTrail
        | I::ToggleTrailRecord(_)
        | I::OpenArtifact
        | I::OpenArtifactAt(_)
        | I::BeginReply
        | I::ReplyWithOption
        | I::PickOption(_)
        | I::PageReplyUnblock
        | I::ApproveReview(_)
        | I::ToggleStep
        | I::MoveStepUp
        | I::MoveStepDown
        | I::SelectStep(_)
        | I::OpenTaskPage
        | I::PeekDetail
        | I::StageRight => For::Task,

        // How the list is looked at.
        I::GoToRow(_)
        | I::ListScrollTo(_)
        | I::StageLeft
        | I::CollapseDetail
        | I::ToggleDoneDrawer
        | I::ToggleArchivedGroup
        | I::ToggleInboxGroup
        | I::FoldGroup
        | I::FoldHeader
        | I::UnfoldHeader
        | I::ToggleMessages
        | I::MarkClear
        | I::SelectNavTab(crate::ui::queue::NavTab::Desk | crate::ui::queue::NavTab::Projects)
        | I::FocusSearch
        | I::PinSearch
        | I::SearchQueryInsert(_)
        | I::SearchQueryInsertText(_)
        | I::SearchQueryBackspace
        | I::SearchQueryDeleteWord
        | I::OpenGroupPicker
        | I::OpenSortPicker => For::Here,

        // A place in the list of one board is what that board said of itself just now.
        I::SelectIndex(_)
        | I::FocusBoardAndSelectIndex(_)
        | I::MarkToggleAt(_)
        | I::SelectProjectRow(_)
        | I::QuickAddSelectIndex(_)
        | I::OpenGroupTarget(_)
        | I::BeginEditProjectTitle => For::Here,

        // What is open on the board with the cursor has the keys: a page, a draft, a list or a card.
        I::Quit
        | I::CloseLayer
        | I::OpenHomePicker
        | I::OpenHelp
        | I::CloseHelp
        | I::HelpQueryInsert(_)
        | I::HelpQueryInsertText(_)
        | I::HelpQueryBackspace
        | I::HelpQueryDeleteWord
        | I::HelpScrollUp
        | I::HelpScrollDown
        | I::OpenCommandPalette
        | I::CommandNext
        | I::CommandPrev
        | I::ConfirmCommand
        | I::SelectCommand(_)
        | I::CloseCommandSurface
        | I::CommandQueryInsert(_)
        | I::CommandQueryInsertText(_)
        | I::CommandQueryBackspace
        | I::CommandQueryDeleteWord
        | I::PageScrollTo(_)
        | I::PageScrollUp
        | I::PageScrollDown
        | I::PageWheelScrollUp
        | I::PageWheelScrollDown
        | I::FormFocusNext
        | I::FormFocusPrev
        | I::FocusFormField(_)
        | I::FocusFormCursor(..)
        | I::ToggleThreadEditing
        | I::ToggleDueEditing
        | I::FormCycleScope
        | I::FormAssigneeNext
        | I::FormAssigneePrev
        | I::OpenFormDropdown(_)
        | I::FormDropdownNext
        | I::FormDropdownPrev
        | I::ConfirmFormDropdown
        | I::CancelFormDropdown
        | I::SelectFormDropdownOption(_)
        | I::EditInsert(_)
        | I::EditInsertText(_)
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
        | I::ConfirmEdit
        | I::ConfirmEditNext
        | I::CancelEdit
        | I::ShiftEnterAsCtrlJ
        | I::QuickAddInsert(_)
        | I::QuickAddInsertText(_)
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
        | I::QuickAddSave
        | I::QuickAddSaveNext
        | I::QuickAddCompleteNext
        | I::QuickAddCompletePrev
        | I::QuickAddCompleteAt(_)
        | I::ExpandQuickAdd
        | I::CancelQuickAdd
        | I::QuickAddDiscard
        | I::ProjectPickerNext
        | I::ProjectPickerPrev
        | I::ConfirmProjectChoice
        | I::CancelProjectPicker
        | I::ConfirmProjectTitle
        | I::CancelProjectTitle
        | I::SelectProjectOption(_)
        | I::ProjectPickerSwitchTab
        | I::ProjectPickerCycleSort
        | I::SelectPickerTab(_)
        | I::RemoveAssigneeName
        | I::ListPickerUndo
        | I::ListPickerNext
        | I::ListPickerPrev
        | I::ListPickerTabNext
        | I::ListPickerTabPrev
        | I::SelectListPickerTab(_)
        | I::ConfirmListPicker
        | I::CancelListPicker
        | I::SelectListOption(_)
        | I::ListPickerQueryInsert(_)
        | I::ListPickerQueryInsertText(_)
        | I::ListPickerQueryBackspace
        | I::ListPickerQueryDeleteWord
        | I::SwitchListPickerTab(_)
        | I::AfterPickerPin
        | I::AfterPickerClear
        | I::RetrySave
        | I::CancelSave
        | I::ConfirmCleanup
        | I::KeepCleanup
        | I::CancelCleanup
        | I::MergeCleanup
        | I::ConfirmDispatch
        | I::CancelDispatch
        | I::StartWithoutRelaunch
        | I::CleanupScrollUp
        | I::CleanupScrollDown
        | I::CleanupSelectUp
        | I::CleanupSelectDown
        | I::CleanupRunSelected
        | I::CleanupClickOption(_)
        | I::BlockCardConfirm
        | I::BlockCardCancel
        | I::BlockCardNextField
        | I::BlockCardPrevField
        | I::BlockCardLeft
        | I::BlockCardRight
        | I::BlockCardNewline
        | I::ReplySave
        | I::ReplySaveUnblock
        | I::ReplySaveStart
        | I::ReplySaveBeforeLaunch
        | I::ReplyApprove
        | I::OpenSyncCard
        | I::SyncKeepMine
        | I::SyncKeepHome
        | I::CloseSyncCard
        | I::CopyTyped
        | I::DiscardTyped
        | I::LaunchUnarchive
        | I::LaunchKeepArchived => For::Here,
    }
}
