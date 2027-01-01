//! Shared integration executable. Keep process-state-mutating suites isolated in Cargo.toml.
//! Add new suites here; cli_discovery checks that every root test file is registered once.

// Shared fixture, not a suite (`pub(crate)` keeps cli_discovery from counting it).
#[cfg(unix)]
#[path = "support/pty.rs"]
pub(crate) mod pty;
#[cfg(unix)]
#[path = "support/stub.rs"]
pub(crate) mod stub;

#[cfg(unix)]
#[path = "support/lock_probe.rs"]
pub(crate) mod lock_probe;
#[cfg(unix)]
#[path = "support/machines.rs"]
pub(crate) mod machines;

mod archive_launch_card;
mod artifact_opener_process;
mod board_artifacts;
mod board_backup_process;
mod board_blocks;
mod board_cleanup_card;
mod board_env_target;
mod board_envs;
mod board_paper_trail;
mod board_project_title;
#[cfg(unix)]
mod board_pty_smoke;
mod board_start_cards;
mod cli_after;
mod cli_archive;
mod cli_artifacts;
mod cli_backup;
mod cli_checks;
mod cli_compound;
mod cli_discovery;
mod cli_dispatch;
mod cli_due;
mod cli_edit;
#[cfg(unix)]
mod cli_focus;
mod cli_guide;
mod cli_help;
#[cfg(unix)]
mod cli_home;
#[cfg(unix)]
mod cli_home_names;
#[cfg(unix)]
mod cli_home_routing;
mod cli_list_agent;
#[cfg(unix)]
mod cli_places;
mod cli_receipts;
mod cli_router_process;
#[cfg(unix)]
mod cli_runner;
#[cfg(unix)]
mod cli_serve;
mod cli_status;
mod cli_steps;
mod cli_terminal_escape;
mod cli_trash;
mod cli_watch;
mod docs_parity;
mod e2e_persist;
mod edit_target_binding;
mod f6_save_recovery;
mod footer_fit;
mod git_base;
mod host_scripts;
mod host_scripts_windows;
mod manifest;
#[cfg(unix)]
mod multi_home_isolation;
mod no_lib_test_path_swap;
mod queue_board_edit;
mod queue_board_groups;
mod queue_board_model;
mod queue_board_mouse;
mod queue_board_render;
mod queue_board_verbs;
mod quick_add_capture;
mod quick_add_names;
mod quick_capture_process;
mod scope_resolver;
mod setup_herdr;
mod setup_rex;
mod setup_safety;
mod store_persist;
mod trash_store;
mod v1_keymap_guard;
mod wide_task_split;
