//! tsk library root.

pub use tsk_domain::{activity, age, context, domain, queue, scope, text, wrap};
pub use tsk_store::{agents, backup, delivery, fsperm, net, process, store, update, worker_hub};
pub use tsk_dispatch::{dispatch, git_base};

pub mod announcements;
pub mod app;
pub mod board_pane;
pub mod capture;
pub mod cli;
pub mod guides;
pub mod save_recovery;
pub mod setup;
pub mod setup_agent;
#[cfg(all(test, unix))]
#[path = "../tests/support/stub.rs"]
pub(crate) mod test_stub;
pub mod ui;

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
