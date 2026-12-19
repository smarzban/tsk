//! Layered UI input state machine for `BoardModel` (Step A shadow layer).
//!
//! During Step A, `ShadowUiState` mirrors every transition alongside the legacy flat
//! fields so `debug_assert_eq!` in `input_mode_local()` and `has_unsaved_work()` proves
//! zero divergence across the full test suite before legacy fields are deleted.

use crate::ui::capture::CaptureField;

use super::{BoardForm, BoardInputMode};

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

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(in crate::ui::board) enum ShadowModal {
    LaunchCard,
    Cleanup,
    Dispatch,
    BlockCard,
    ProjectPicker,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(in crate::ui::board) enum ShadowInline {
    Search,
    QuickAdd,
    RowReply,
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
            CaptureField::Base => Self::Field(CaptureField::Base, FieldState::Select),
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
            Self::Field(CaptureField::Base, _) => BoardInputMode::SelectBase,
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

/// Shadow layered state matching `UiState`'s precedence order:
/// 1. Help override
/// 2. Palette override
/// 3. Save recovery (separate layer above modal)
/// 4. Active modal (`LaunchCard | Cleanup | Dispatch | BlockCard`)
/// 5. Inline project title editor (can sit over `ProjectPicker`)
/// 6. `ProjectPicker` modal
/// 7. Base surface (`TaskPage` reads as `Normal` when board column is focused)
#[derive(Debug, Clone, Default)]
pub(in crate::ui::board) struct ShadowUiState {
    pub(in crate::ui::board) help: bool,
    pub(in crate::ui::board) palette: bool,
    pub(in crate::ui::board) recovery: bool,
    pub(in crate::ui::board) modal: Option<ShadowModal>,
    pub(in crate::ui::board) project_title: bool,
    pub(in crate::ui::board) picker: Option<PickerReturn>,
    pub(in crate::ui::board) inline: Option<ShadowInline>,
    pub(in crate::ui::board) surface: ActiveSurface,
}

impl ShadowUiState {
    /// Project the layered state onto the flat `BoardInputMode` enum, matching
    /// `input_mode_local()`'s exact precedence order.
    pub(in crate::ui::board) fn project(
        &self,
        board_column_focused: bool,
        cleanup_can_clean_any: bool,
    ) -> BoardInputMode {
        if self.help {
            return BoardInputMode::Help;
        }
        if self.palette {
            return BoardInputMode::Palette;
        }
        if self.recovery {
            return BoardInputMode::SaveRecovery;
        }
        match self.modal {
            Some(ShadowModal::LaunchCard) => return BoardInputMode::LaunchCard,
            Some(ShadowModal::Cleanup) => {
                return if cleanup_can_clean_any {
                    BoardInputMode::CleanupConfirm
                } else {
                    BoardInputMode::CleanupDirtyConfirm
                };
            }
            Some(ShadowModal::Dispatch) => return BoardInputMode::DispatchConfirm,
            Some(ShadowModal::BlockCard) => return BoardInputMode::BlockCard,
            Some(ShadowModal::ProjectPicker) | None => {}
        }
        if self.project_title {
            return BoardInputMode::EditProjectTitle;
        }
        if self.modal == Some(ShadowModal::ProjectPicker) {
            return BoardInputMode::ProjectPicker;
        }
        let base = self.base_mode();
        if board_column_focused && base == BoardInputMode::TaskPage {
            BoardInputMode::Normal
        } else {
            base
        }
    }

    pub(in crate::ui::board) fn base_mode(&self) -> BoardInputMode {
        if self.picker.is_some() {
            return BoardInputMode::ListPicker;
        }
        match self.inline {
            Some(ShadowInline::Search) => BoardInputMode::Search,
            Some(ShadowInline::QuickAdd) => BoardInputMode::QuickAdd,
            Some(ShadowInline::RowReply) => BoardInputMode::EditReply,
            None => self.surface.to_mode(),
        }
    }

    /// Match legacy `has_unsaved_work()`, which unwraps `Help` once or `Search` once
    /// over raw `input_mode`. Help over Search stops at `Search`.
    pub(in crate::ui::board) fn base_mode_without_help_or_search(&self) -> BoardInputMode {
        if self.picker.is_some() {
            return BoardInputMode::ListPicker;
        }
        match self.inline {
            Some(ShadowInline::Search) if self.help => BoardInputMode::Search,
            Some(ShadowInline::Search) => self.surface.to_mode(),
            Some(ShadowInline::QuickAdd) => BoardInputMode::QuickAdd,
            Some(ShadowInline::RowReply) => BoardInputMode::EditReply,
            None => self.surface.to_mode(),
        }
    }

    pub(in crate::ui::board) fn close_help(&mut self) {
        self.help = false;
    }

    pub(in crate::ui::board) fn close_modal(&mut self) {
        self.modal = None;
    }

    pub(in crate::ui::board) fn open_picker(&mut self, return_to: PickerReturn) {
        self.picker = Some(return_to);
    }

    pub(in crate::ui::board) fn close_picker(&mut self) {
        if let Some(return_to) = self.picker.take() {
            if return_to == PickerReturn::Board {
                self.inline = None;
                self.surface = ActiveSurface::Board;
            }
        }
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
        self.inline = Some(ShadowInline::QuickAdd);
    }

    pub(in crate::ui::board) fn set_search(&mut self) {
        if self.inline != Some(ShadowInline::Search) {
            self.inline = Some(ShadowInline::Search);
        }
    }

    pub(in crate::ui::board) fn clear_search(&mut self) {
        if self.inline == Some(ShadowInline::Search) {
            self.inline = None;
        }
    }
}
