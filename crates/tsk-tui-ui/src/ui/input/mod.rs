//! Board and capture keyboard maps: key events → intents.
//!
//! Host open-board is not an in-app key.

mod capture;
mod forms;
mod help_catalog;
mod intent;
mod keymap;
mod normal;

pub use self::capture::{
    intent_primary_capture_action, map_capture_key, map_capture_key_state, map_capture_paste_state,
    primary_capture_action_sample_focus, primary_capture_action_sample_key,
};
pub use self::forms::{map_board_form_key, map_edit_paste, map_quick_add_key, map_task_form_key};
pub use self::help_catalog::{help_card_lines, help_card_lines_for_query};
pub(crate) use self::help_catalog::{help_card_lines_shared, HelpFor};
pub use self::intent::{
    intent_repeats, BoardIntent, CaptureIntent, HomePress, MarkDirection, PrimaryCaptureAction,
    CAPTURE_HELP_LINE, CAPTURE_NOTES_HELP_LINE, CAPTURE_SAVE_RECOVERY_HELP_LINE,
    COMMAND_SURFACE_HELP_LINE, HELP_SURFACE_HELP_LINE, LAUNCH_CARD_HELP_LINE,
    PRIMARY_CAPTURE_ACTIONS, SAVE_RECOVERY_HELP_LINE, SEARCH_HELP_LINE,
};
pub use self::keymap::{normal_help_bindings, normal_mode_keymap};
pub use self::normal::{map_key, route_responsive_key, ResponsiveKeyRoute};
