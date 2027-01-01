//! Text and JSON output for headless command results.

mod approve;
mod error;
mod help;
mod help_board;
mod help_tasks;
mod home;
mod human;
mod json;
mod list_human;
mod list_json;
mod project;
mod runner;
mod serve;
mod setup;
mod sync;

#[cfg(test)]
mod tests;

pub use approve::{approve_help, approve_rejected, approve_usage, approved, owner_key};
pub use error::{
    archive_rejected, archive_usage, artifacts_rejected, artifacts_usage, backup_usage,
    board_usage, capture_usage, checks_rejected, checks_usage, clean_rejected, clean_usage,
    dispatch_rejected, dispatch_usage, edit_rejected, edit_usage, focus_rejected, focus_usage,
    guide_usage, help_usage, list_rejected, list_usage, merge_rejected, project_title_rejected,
    project_usage, rejected, reply_rejected, reply_usage, restore_usage, setup_error,
    setup_herdr_error, status_rejected, status_usage, steps_rejected, steps_usage, trash_rejected,
    trash_usage, usage, watch_rejected, watch_usage,
};
pub use help::{add_help, list_help, top_level_help, watch_help};
pub use help_board::{
    archive_help, backup_help, capture_help, guide_help, project_help, restore_help, setup_help,
    trash_help, update_help,
};
pub use help_tasks::{
    artifacts_help, checks_help, clean_help, dispatch_help, edit_help, focus_help, reply_help,
    status_help, steps_help,
};
pub use home::{each_home, home_done, home_help, home_usage, OfHome};
pub use human::status_name;
pub use human::{
    added, archived, archived_many, artifacts, checks, checks_many, cleaned, cleaned_merged,
    dispatched, edited, edited_many, focused, merged, plan, project_archived, project_titled,
    prompt_preview, replied, replied_and_sent, status, status_dispatched, status_many,
    status_replied, steps, trash_restored, watch_event,
};
pub(crate) use json::dispatch_receipt;
pub use json::{
    archived_json, archived_many_json, artifacts_json, checks_json, checks_many_json,
    compact_stdout, dispatched_json, edited_json, edited_many_json, merge_partial_json,
    replied_json, status_json, status_many_json, steps_json, StatusExtras,
};
pub use list_human::list;
pub(crate) use list_json::{check_watch_fields, list_row_value};
pub use project::{project_added, project_checkout_rejected, project_linked, quiet};
pub use runner::{
    runner_enrolled, runner_forgot, runner_help, runner_placed, runner_standing, runner_trusts,
    runner_usage,
};
pub use serve::{
    device_revoked, devices_listed, home_failed, home_rejected, join_help, join_usage, joined,
    pairing_opened, runner_revoked, serve_help, serve_usage,
};
pub use setup::{
    setup, setup_agent_batch, setup_agent_detected_ids, setup_agent_exists, setup_agent_listed,
    setup_agent_written, setup_probe, setup_rex,
};
pub use sync::{sync_help, sync_usage, synced};
