//! Queue-board presentation, split by state, commands, reduction, chrome, and drawing.

mod apply;
mod block;
mod chrome;
mod cleanup_card;
mod commands;
mod dispatch_card;
mod draw;
mod launch_card;
mod model;
#[cfg(test)]
mod paint_oracle;
mod project_title;
mod selector;
mod snapshot;
mod sync_card;
mod typed_card;
mod view_cache;

pub use apply::{
    apply_intent, board_intent_may_persist, ctrl_s_starts, ROW_DOUBLE_CLICK_WINDOW,
    SHIFT_ENTER_AS_CTRL_J_HINT,
};
pub use block::{BlockCard, BlockCardField, BlockTarget, OnKind};
pub use block::{BLOCK_REPLACED, NOTHING_TO_SEND_BACK};
pub use chrome::DELETE_NOTICE_UNDO;
pub use cleanup_card::{CleanupChoice, CleanupOption, RowVerdict};
pub use commands::{resolve_board_command, BoardCommand, CommandSurface};
pub use dispatch_card::DispatchChoice;
pub use draw::scratch_hit_map;
#[cfg(any(test, feature = "test-support"))]
pub use draw::scratch_hit_maps;
pub use draw::{board_hit_map, board_verb_items, draw_board};
pub use launch_card::{LaunchChoice, LaunchPrompt};
pub(crate) use model::RUNS_ON;
pub use model::{
    nothing_to_dispatch, project_option_label, AllFolds, AllHome, AllView, BoardInputMode,
    BoardLayout, BoardModel, BoardTab, BulkCleanup, BulkDispatchRun, CleanupCheck, CleanupCheckFor,
    CleanupPr, CleanupPrompt, CleanupRow, CleanupRowState, CleanupRun, CleanupRunRow, Completion,
    ConvergedLine, DispatchPrompt, FilterTab, HomeChoice, HomeEntry, HomeStatus, Inspection,
    IntentOutcome, LandedInspections, Lens, ListPickerKind, MergedPr, PendingLaunch, PickerTab,
    ProjectScopeOption, ProjectsView, RelaunchPrompt, ReplyRun, ReviewLaunchRun, Said,
    SaveResolution, SharedBulkDispatch, SharedFocus, SharedReviewLaunch, SingleDispatch,
    StartAnywayPrompt, Suggestion, WorkspaceCloseRun, BOARD_TITLE, CLEANUP_BUSY, FINISHING_CLEANUP,
    REFRESHING_BRANCHES,
};
pub use selector::{CardChoice, CardOption, OptionCard, OptionSelector, CARD_ENTER_GUARD};
pub use sync_card::{SyncChoice, SyncPart, SyncPrompt, SyncTask, SyncTrouble};
pub use typed_card::{TypedCard, TypedText};
