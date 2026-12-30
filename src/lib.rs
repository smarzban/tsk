//! tsk library root.

pub use tsk_cli::{cli, setup, setup_agent};
pub use tsk_dispatch::{dispatch, git_base};
pub use tsk_domain::{activity, age, context, device, domain, placement, queue, scope, text, wrap};
pub use tsk_store::{
    agents, backup, delivery, devices, fsperm, homes, net, process, repository, runner, signing,
    spool, store, update, worker_hub,
};
pub use tsk_transport as transport;
pub use tsk_tui_ui::{capture, linked_branches, save_recovery, ui};

pub mod announcements;
pub mod app;
pub mod board_pane;
pub mod guides;
pub mod open;

pub use board_pane::{find_board_pane_from_stdin, find_board_pane_id};

/// Run the tsk binary entrypoint with argv-style arguments.
///
/// Default mode is the Tasks board. Pass `capture` (or set `TSK_MODE=capture`) for
/// quick capture: the board session seeded onto the expanded quick-add page (exits
/// after save or cancel).
///
/// `--find-board-pane` is handled by the binary (`main`) before this entry.
pub fn run(
    args: impl IntoIterator<Item = impl AsRef<str>>,
) -> Result<(), Box<dyn std::error::Error>> {
    app::run(args)
}
