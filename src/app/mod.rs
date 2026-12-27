//! Application entry: mode select, load store/context, run Board or Capture UI.

use std::env;
use std::error::Error;
use std::path::PathBuf;

pub mod backend;
mod bootstrap;
mod cleanup;
mod dispatch_flow;
mod orchestrator;
mod persistence;
mod routing;
mod runtime;
mod selection_drag;
mod session;
mod terminal;
pub use crate::worker_hub;

pub use bootstrap::{
    load_board, load_board_for_quick_capture, load_board_model, load_snapshot,
    quick_capture_finished, seed_quick_capture,
};
pub use cleanup::{
    confirm_cleanup_with_host, finish_queued_cleanup_with_host,
    offer_bulk_cleanup_prompt_with_host, offer_cleanup_prompt_with_host, poll_cleanup_runs,
    BulkCleanupOffer, CleanupConfirmed, CleanupOffer, CLEANUP_BUSY,
};
pub use dispatch_flow::{
    dispatch_task_with_host, land_bulk_dispatch_with_host, open_bulk_dispatch_card,
};
pub use persistence::{
    apply_board_intent_with_save_recovery, board_intent_needs_fresh_state,
    confirm_edit_refusal_against_the_record, refresh_before_mutation, BoardSaveContext,
};
pub use runtime::{
    board_frame, board_idle_tick, board_poll_duration, revalidate_board_from_store,
    take_pending_after_paint, FramePoll, StoreWatch,
};
pub use selection_drag::{drag_content_area, tick_drag_autoscroll};

// Internal re-exports consumed by `session.rs` and `crate::app::ClosingSummary`.
use crate::store::default_state_dir;
use backend::BoardBackend;
use bootstrap::{hold_board_presence, load_board_inner};
use dispatch_flow::ClosingSummary;
use orchestrator::handle_board_intent_in;
use routing::mouse::{
    board_mouse_click_intent_after_focus, board_scrollbar_mouse_route, mouse_intent_target,
    press_survives_off_focus, ReflowRowClick,
};
use routing::{
    board_key_intent, board_paste_intent, board_takes_key, dispatch_board_intent_in,
    BoardDispatchRoute, BoardIntentTarget, RoutedBoardIntent,
};
use runtime::{board_background_step, run_board_loop};
use selection_drag::{clamp_position_to_area, copy_drag_selection};
use terminal::{redraw_on_request, sync_frame_presentation, terminal_area};

#[cfg(test)]
mod tests;

/// Env var set by open-capture launcher for the quick-capture popup session.
pub const MODE_ENV: &str = "TSK_MODE";

/// One binary, two modes (Board default; Capture is quick capture: the board session
/// seeded onto the expanded quick-add page).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum AppMode {
    /// Primary Tasks board.
    Board,
    /// Quick-capture popup (expanded quick-add page).
    Capture,
}

/// Resolve the TUI mode from an explicit mode-env value and remaining argv (after argv0).
///
/// Default is [`AppMode::Board`]. `capture` (env string or arg) selects Capture. Process command
/// validation belongs to [`crate::cli::router`]. Prefer this pure helper in tests.
pub fn resolve_mode_from<S: AsRef<str>>(
    mode_env: Option<&str>,
    args: impl IntoIterator<Item = S>,
) -> AppMode {
    if mode_env.is_some_and(|v| v.eq_ignore_ascii_case("capture")) {
        return AppMode::Capture;
    }

    let mut iter = args.into_iter();
    // Skip program name when present.
    let _argv0 = iter.next();
    for arg in iter {
        if arg.as_ref().eq_ignore_ascii_case("capture") {
            return AppMode::Capture;
        }
    }
    AppMode::Board
}

/// Resolve the TUI mode from `TSK_MODE` and remaining argv (after argv0).
pub fn resolve_mode<S: AsRef<str>>(args: impl IntoIterator<Item = S>) -> AppMode {
    resolve_mode_from(env::var(MODE_ENV).ok().as_deref(), args)
}

/// Binary entry used by `main`. Default mode is the Tasks board.
///
/// Pass `capture` argv (or `TSK_MODE=capture`) for the quick-capture popup: the board
/// session seeded onto the expanded quick-add page (exits after save or cancel).
pub fn run(args: impl IntoIterator<Item = impl AsRef<str>>) -> Result<(), Box<dyn Error>> {
    let args: Vec<String> = args
        .into_iter()
        .map(|arg| arg.as_ref().to_owned())
        .collect();
    let quick_capture = resolve_mode(&args) == AppMode::Capture;
    let state_dir = match quick_capture {
        // The router already refused any other argument after `capture`.
        true => {
            let tail = args.iter().skip_while(|arg| *arg != "capture").skip(1);
            let chosen = crate::cli::router::capture_state_dir(tail).ok().flatten();
            chosen.unwrap_or_else(default_state_dir)
        }
        false => default_state_dir(),
    };
    // A device of another machine's board opens no store of its own, not even an empty one.
    let joined = crate::cli::home::joined(&state_dir);
    if let Some(credentials) = joined.map_err(|error| error.message().to_string())? {
        return run_elsewhere(credentials, state_dir, quick_capture);
    }
    match quick_capture {
        true => run_capture(state_dir),
        false => run_board(),
    }
}

/// Quick capture: the board session seeded onto the expanded quick-add page.
///
/// The popup lives exactly as long as that draft: a persisted save closes it, an
/// explicit discard closes it, and a failed save keeps it open in recovery.
fn run_capture(state_dir: PathBuf) -> Result<(), Box<dyn Error>> {
    let _presence = hold_board_presence(&state_dir);
    let (store, mut domain, mut model) = load_board_inner(state_dir, false)?;
    let snapshot = load_snapshot(&domain);
    seed_quick_capture(&mut domain, &mut model, &snapshot);
    run_board_loop(store, domain, model, true)
}

/// The board of Home, or a quick capture onto it.
fn run_elsewhere(
    credentials: crate::devices::HomeCredentials,
    state_dir: PathBuf,
    quick_capture: bool,
) -> Result<(), Box<dyn Error>> {
    crate::scope::with_projects_elsewhere(true, || {
        let mut board = backend::open_elsewhere(credentials, state_dir)?;
        let mut model = bootstrap::model_elsewhere(&board, !quick_capture);
        if quick_capture {
            let snapshot = board.backend.snapshot(&board.domain);
            seed_quick_capture(&mut board.domain, &mut model, &snapshot);
        }
        run_board_loop(board.backend, board.domain, model, quick_capture)
    })
}

fn run_board() -> Result<(), Box<dyn Error>> {
    let _presence = hold_board_presence(&default_state_dir());
    let (store, domain, model) = load_board()?;
    crate::git_base::remember_fetches_in(store.path());
    run_board_loop(store, domain, model, false)
}
