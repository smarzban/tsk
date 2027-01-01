//! Layered UI input state machine for `BoardModel`.
//!
//! `UiState` is the single writer of board input mode. Payloads live inside the layer
//! enum variants that own them, making tag-without-payload, payload-without-tag, and
//! stale return-mode combinations unrepresentable.

use std::cell::Cell;

use crate::ui::capture::CaptureField;
use crate::ui::mouse::BoardPopup;

use super::super::block::{BlockCard, RowReply};
use super::super::commands::CommandSurface;
use super::super::launch_card::LaunchPrompt;
use super::super::project_title::ProjectTitleEdit;
use super::super::sync_card::SyncPrompt;
use super::super::typed_card::TypedCard;
use super::chrome_state::DeleteNotice;
use super::{
    BoardForm, BoardInputMode, CleanupPrompt, DispatchPrompt, ListPickerState, ProjectPickerState,
};

/// Presentation overrides sitting above recovery and modals.
#[derive(Debug, Clone, Default)]
pub(in crate::ui::board) struct PresentationOverrides {
    pub(in crate::ui::board) help: Option<HelpCard>,
    pub(in crate::ui::board) palette: Option<PaletteState>,
}

/// Focused help-card state, allocated only while Help is open.
#[derive(Debug, Clone)]
pub(in crate::ui::board) struct HelpCard {
    pub(in crate::ui::board) query: String,
    pub(in crate::ui::board) scroll: usize,
    pub(in crate::ui::board) max_scroll: Cell<usize>,
}

impl Default for HelpCard {
    fn default() -> Self {
        Self {
            query: String::new(),
            scroll: 0,
            max_scroll: Cell::new(usize::MAX),
        }
    }
}

/// Command-palette state, allocated only while the palette is open.
#[derive(Debug, Clone, Default)]
pub(in crate::ui::board) struct PaletteState {
    pub(in crate::ui::board) query: String,
    pub(in crate::ui::board) selected: usize,
}

/// Save-recovery layer sitting ABOVE `modal`, so a held block card or project picker
/// survives a failed save (and Help can sit over SaveRecovery).
#[derive(Debug, Clone, Default)]
pub(in crate::ui::board) struct SaveRecoveryState {
    pub(in crate::ui::board) proxy: bool,
    pub(in crate::ui::board) suspended: Option<DeleteNotice>,
}

/// The single active modal card or project picker. Its payload lives inside the variant.
#[derive(Debug, Clone)]
pub(in crate::ui::board) enum ActiveModal {
    LaunchCard(LaunchPrompt),
    Sync(SyncPrompt),
    Typed(TypedCard),
    Cleanup(CleanupPrompt),
    Dispatch(DispatchPrompt),
    BlockCard(BlockCard),
    ProjectPicker {
        state: ProjectPickerState,
        title_edit: Option<ProjectTitleEdit>,
    },
}

/// How closing a list picker restores what sits beneath it.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(in crate::ui::board) enum PickerReturn {
    /// Return to whatever surface/inline state was active before the picker opened
    /// (assignee, base, after, waiting-on pickers).
    Beneath,
    /// Hard-reset to the board root (`Normal`) on confirm or cancel
    /// (thread filter, projects view, desk filter, group-by, sort-by pickers).
    Board,
}

/// Open searchable list picker and how it restores focus on close.
#[derive(Debug, Clone)]
pub(in crate::ui::board) struct ListPicker {
    pub(in crate::ui::board) state: ListPickerState,
    pub(in crate::ui::board) return_to: PickerReturn,
}

/// Inline input owning keys above the base surface (but below pickers and modals).
#[derive(Debug, Clone)]
pub(in crate::ui::board) enum InlineInput {
    Search,
    QuickAdd,
    RowReply(RowReply),
    ProjectTitle(ProjectTitleEdit),
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(in crate::ui::board) enum FieldState {
    Select,
    Edit,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(in crate::ui::board) enum PageFocus {
    View,
    CaptureSteps,
    Field(CaptureField, FieldState),
    Dropdown,
    Step,
    Reply,
}

impl PageFocus {
    pub(in crate::ui::board) fn from_form_parent(form: &BoardForm) -> Self {
        match form.focus {
            CaptureField::Title => Self::Field(CaptureField::Title, FieldState::Edit),
            CaptureField::Notes => Self::Field(CaptureField::Notes, FieldState::Edit),
            CaptureField::Thread if form.is_task() => {
                Self::Field(CaptureField::Thread, FieldState::Select)
            }
            CaptureField::Thread => Self::Field(CaptureField::Thread, FieldState::Edit),
            CaptureField::Scope => Self::Field(CaptureField::Scope, FieldState::Edit),
            CaptureField::Assignee => Self::Field(CaptureField::Assignee, FieldState::Edit),
            CaptureField::Env => Self::Field(CaptureField::Env, FieldState::Select),
            CaptureField::Base => Self::Field(CaptureField::Base, FieldState::Select),
            CaptureField::Checkout => Self::Field(CaptureField::Checkout, FieldState::Select),
            CaptureField::Due if form.is_task() => {
                Self::Field(CaptureField::Due, FieldState::Select)
            }
            CaptureField::Due => Self::Field(CaptureField::Due, FieldState::Edit),
            CaptureField::After => Self::Field(CaptureField::After, FieldState::Select),
        }
    }

    pub(in crate::ui::board) fn to_mode(self) -> BoardInputMode {
        match self {
            Self::View => BoardInputMode::TaskPage,
            Self::CaptureSteps => BoardInputMode::CapturePage,
            Self::Field(CaptureField::Title, _) => BoardInputMode::EditTitle,
            Self::Field(CaptureField::Notes, _) => BoardInputMode::EditNotes,
            Self::Field(CaptureField::Thread, FieldState::Select) => BoardInputMode::SelectThread,
            Self::Field(CaptureField::Thread, FieldState::Edit) => BoardInputMode::EditThread,
            Self::Field(CaptureField::Env, _) => BoardInputMode::SelectEnv,
            Self::Field(CaptureField::Base, _) => BoardInputMode::SelectBase,
            Self::Field(CaptureField::Checkout, _) => BoardInputMode::SelectCheckout,
            Self::Field(CaptureField::After, _) => BoardInputMode::SelectAfter,
            Self::Field(CaptureField::Due, FieldState::Select) => BoardInputMode::SelectDue,
            Self::Field(CaptureField::Due, FieldState::Edit) => BoardInputMode::EditDue,
            Self::Field(CaptureField::Scope, _) => BoardInputMode::EditScope,
            Self::Field(CaptureField::Assignee, _) => BoardInputMode::EditAssignee,
            Self::Dropdown => BoardInputMode::FormDropdown,
            Self::Step => BoardInputMode::EditStep,
            Self::Reply => BoardInputMode::EditReply,
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub(in crate::ui::board) enum ActiveSurface {
    #[default]
    Board,
    Page(PageFocus),
}

impl ActiveSurface {
    pub(in crate::ui::board) fn to_mode(self) -> BoardInputMode {
        match self {
            Self::Board => BoardInputMode::Normal,
            Self::Page(focus) => focus.to_mode(),
        }
    }
}

/// Layered input state machine for one board seat.
///
/// Precedence order in [`Self::project`]:
/// 1. Help override
/// 2. Palette override
/// 3. Save recovery (separate layer above `modal`)
/// 4. Active modal (`LaunchCard | Sync | Typed | Cleanup | Dispatch | BlockCard`)
/// 5. Inline project title editor (either inside `ProjectPicker` or standalone)
/// 6. `ProjectPicker` modal
/// 7. Base surface (`TaskPage` reads as `Normal` when board column is focused)
#[derive(Debug, Clone, Default)]
pub(in crate::ui::board) struct UiState {
    pub(in crate::ui::board) overrides: PresentationOverrides,
    pub(in crate::ui::board) recovery: Option<SaveRecoveryState>,
    pub(in crate::ui::board) modal: Option<ActiveModal>,
    pub(in crate::ui::board) picker: Option<ListPicker>,
    pub(in crate::ui::board) inline: Option<InlineInput>,
    pub(in crate::ui::board) surface: ActiveSurface,
}

impl UiState {
    /// Project the layered state onto the flat public `BoardInputMode` enum.
    pub(in crate::ui::board) fn project(&self, board_column_focused: bool) -> BoardInputMode {
        if self.overrides.help.is_some() {
            return BoardInputMode::Help;
        }
        if self.overrides.palette.is_some() {
            return BoardInputMode::Palette;
        }
        if self.recovery.is_some() {
            return BoardInputMode::SaveRecovery;
        }
        match self.modal.as_ref() {
            Some(ActiveModal::LaunchCard(_)) => return BoardInputMode::LaunchCard,
            Some(ActiveModal::Sync(_)) => return BoardInputMode::SyncCard,
            Some(ActiveModal::Typed(_)) => return BoardInputMode::TypedCard,
            Some(ActiveModal::Cleanup(prompt)) => {
                return if prompt.can_clean_any() {
                    BoardInputMode::CleanupConfirm
                } else {
                    BoardInputMode::CleanupDirtyConfirm
                };
            }
            Some(ActiveModal::Dispatch(_)) => return BoardInputMode::DispatchConfirm,
            Some(ActiveModal::BlockCard(_)) => return BoardInputMode::BlockCard,
            Some(ActiveModal::ProjectPicker {
                title_edit: Some(_),
                ..
            }) => return BoardInputMode::EditProjectTitle,
            Some(ActiveModal::ProjectPicker {
                title_edit: None, ..
            }) => {
                if matches!(self.inline, Some(InlineInput::ProjectTitle(_))) {
                    return BoardInputMode::EditProjectTitle;
                }
                return BoardInputMode::ProjectPicker;
            }
            None => {}
        }
        if matches!(self.inline, Some(InlineInput::ProjectTitle(_))) {
            return BoardInputMode::EditProjectTitle;
        }
        let base = self.base_mode();
        if board_column_focused && base == BoardInputMode::TaskPage {
            BoardInputMode::Normal
        } else {
            base
        }
    }

    pub(in crate::ui::board) fn popup(&self) -> BoardPopup {
        if self.recovery.is_some() {
            return BoardPopup::SaveRecovery;
        }
        match self.modal.as_ref() {
            Some(ActiveModal::LaunchCard(_)) => BoardPopup::LaunchCard,
            Some(ActiveModal::Sync(_)) => BoardPopup::SyncCard,
            Some(ActiveModal::Typed(_)) => BoardPopup::TypedCard,
            Some(ActiveModal::Cleanup(_)) => BoardPopup::CleanupConfirm,
            Some(ActiveModal::Dispatch(_)) => BoardPopup::DispatchConfirm,
            Some(ActiveModal::BlockCard(_)) => BoardPopup::BlockCard,
            Some(ActiveModal::ProjectPicker { .. }) => BoardPopup::ProjectPicker,
            None => BoardPopup::None,
        }
    }

    pub(in crate::ui::board) fn command_surface(&self) -> CommandSurface {
        if self.overrides.palette.is_some() {
            CommandSurface::Palette
        } else {
            CommandSurface::None
        }
    }

    pub(in crate::ui::board) fn base_mode(&self) -> BoardInputMode {
        if self.picker.is_some() {
            return BoardInputMode::ListPicker;
        }
        match self.inline.as_ref() {
            Some(InlineInput::Search) => BoardInputMode::Search,
            Some(InlineInput::QuickAdd) => BoardInputMode::QuickAdd,
            Some(InlineInput::RowReply(_)) => BoardInputMode::EditReply,
            Some(InlineInput::ProjectTitle(_)) => BoardInputMode::EditProjectTitle,
            None => self.surface.to_mode(),
        }
    }

    /// The underlying mode inspected by `has_unsaved_work()`: unwraps `Help` once or
    /// `Search` once. `Help` over `Search` stops at `Search`, and `ListPicker` over a
    /// clean `TaskPage` still yields `ListPicker`.
    pub(in crate::ui::board) fn base_mode_without_help_or_search(&self) -> BoardInputMode {
        if self.picker.is_some() {
            return BoardInputMode::ListPicker;
        }
        match self.inline.as_ref() {
            Some(InlineInput::Search) if self.overrides.help.is_some() => BoardInputMode::Search,
            Some(InlineInput::Search) => self.surface.to_mode(),
            Some(InlineInput::QuickAdd) => BoardInputMode::QuickAdd,
            Some(InlineInput::RowReply(_)) => BoardInputMode::EditReply,
            Some(InlineInput::ProjectTitle(_)) => BoardInputMode::EditProjectTitle,
            None => self.surface.to_mode(),
        }
    }

    pub(in crate::ui::board) fn open_help(&mut self) {
        self.overrides.help = Some(HelpCard::default());
    }

    pub(in crate::ui::board) fn close_help(&mut self) {
        self.overrides.help = None;
    }

    pub(in crate::ui::board) fn help(&self) -> Option<&HelpCard> {
        self.overrides.help.as_ref()
    }

    pub(in crate::ui::board) fn help_mut(&mut self) -> Option<&mut HelpCard> {
        self.overrides.help.as_mut()
    }

    pub(in crate::ui::board) fn open_palette(&mut self) {
        self.overrides.palette = Some(PaletteState::default());
    }

    pub(in crate::ui::board) fn close_palette(&mut self) {
        self.overrides.palette = None;
    }

    pub(in crate::ui::board) fn palette(&self) -> Option<&PaletteState> {
        self.overrides.palette.as_ref()
    }

    pub(in crate::ui::board) fn palette_mut(&mut self) -> Option<&mut PaletteState> {
        self.overrides.palette.as_mut()
    }

    pub(in crate::ui::board) fn project_picker(&self) -> Option<&ProjectPickerState> {
        match self.modal.as_ref() {
            Some(ActiveModal::ProjectPicker { state, .. }) => Some(state),
            _ => None,
        }
    }

    pub(in crate::ui::board) fn project_picker_mut(&mut self) -> Option<&mut ProjectPickerState> {
        match self.modal.as_mut() {
            Some(ActiveModal::ProjectPicker { state, .. }) => Some(state),
            _ => None,
        }
    }

    pub(in crate::ui::board) fn project_title_edit(&self) -> Option<&ProjectTitleEdit> {
        match self.modal.as_ref() {
            Some(ActiveModal::ProjectPicker {
                title_edit: Some(edit),
                ..
            }) => Some(edit),
            _ => match self.inline.as_ref() {
                Some(InlineInput::ProjectTitle(edit)) => Some(edit),
                _ => None,
            },
        }
    }

    pub(in crate::ui::board) fn project_title_edit_mut(&mut self) -> Option<&mut ProjectTitleEdit> {
        match self.modal.as_mut() {
            Some(ActiveModal::ProjectPicker {
                title_edit: Some(edit),
                ..
            }) => Some(edit),
            _ => match self.inline.as_mut() {
                Some(InlineInput::ProjectTitle(edit)) => Some(edit),
                _ => None,
            },
        }
    }

    pub(in crate::ui::board) fn set_project_title_edit(&mut self, edit: ProjectTitleEdit) {
        match self.modal.as_mut() {
            Some(ActiveModal::ProjectPicker { title_edit, .. }) => {
                *title_edit = Some(edit);
            }
            _ => {
                self.inline = Some(InlineInput::ProjectTitle(edit));
            }
        }
    }

    pub(in crate::ui::board) fn take_project_title_edit(&mut self) -> Option<ProjectTitleEdit> {
        match self.modal.as_mut() {
            Some(ActiveModal::ProjectPicker { title_edit, .. }) if title_edit.is_some() => {
                return title_edit.take();
            }
            _ => {}
        }
        match self.inline.take() {
            Some(InlineInput::ProjectTitle(edit)) => Some(edit),
            other => {
                self.inline = other;
                None
            }
        }
    }

    pub(in crate::ui::board) fn take_project_picker(&mut self) -> Option<ProjectPickerState> {
        match self.modal.take() {
            Some(ActiveModal::ProjectPicker { state, .. }) => Some(state),
            other => {
                self.modal = other;
                None
            }
        }
    }

    pub(in crate::ui::board) fn row_reply(&self) -> Option<&RowReply> {
        match self.inline.as_ref() {
            Some(InlineInput::RowReply(row)) => Some(row),
            _ => None,
        }
    }

    pub(in crate::ui::board) fn row_reply_mut(&mut self) -> Option<&mut RowReply> {
        match self.inline.as_mut() {
            Some(InlineInput::RowReply(row)) => Some(row),
            _ => None,
        }
    }

    pub(in crate::ui::board) fn take_row_reply(&mut self) -> Option<RowReply> {
        match self.inline.take() {
            Some(InlineInput::RowReply(row)) => Some(row),
            other => {
                self.inline = other;
                None
            }
        }
    }

    pub(in crate::ui::board) fn open_picker(
        &mut self,
        state: ListPickerState,
        return_to: PickerReturn,
    ) {
        self.picker = Some(ListPicker { state, return_to });
    }

    pub(in crate::ui::board) fn close_picker(&mut self) -> Option<ListPickerState> {
        let picker = self.picker.take()?;
        if picker.return_to == PickerReturn::Board {
            self.inline = None;
            self.surface = ActiveSurface::Board;
        }
        Some(picker.state)
    }

    pub(in crate::ui::board) fn picker_state(&self) -> Option<&ListPickerState> {
        self.picker.as_ref().map(|picker| &picker.state)
    }

    pub(in crate::ui::board) fn picker_state_mut(&mut self) -> Option<&mut ListPickerState> {
        self.picker.as_mut().map(|picker| &mut picker.state)
    }

    pub(in crate::ui::board) fn set_board(&mut self) {
        self.inline = None;
        self.surface = ActiveSurface::Board;
    }

    pub(in crate::ui::board) fn set_page(&mut self, focus: PageFocus) {
        self.inline = None;
        self.surface = ActiveSurface::Page(focus);
    }

    pub(in crate::ui::board) fn set_quick_add(&mut self) {
        self.inline = Some(InlineInput::QuickAdd);
    }

    pub(in crate::ui::board) fn set_search(&mut self) {
        if !matches!(self.inline, Some(InlineInput::Search)) {
            self.inline = Some(InlineInput::Search);
        }
    }

    pub(in crate::ui::board) fn clear_search(&mut self) {
        if matches!(self.inline, Some(InlineInput::Search)) {
            self.inline = None;
        }
    }
}
