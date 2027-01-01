//! Application entry: mode select, load store/context, run Board or Capture UI.

use std::env;
use std::error::Error;
use std::io::{self, IsTerminal};
use std::path::{Path, PathBuf};
use std::time::Instant;

pub mod backend;
mod bootstrap;
mod cleanup;
mod dispatch_flow;
mod home_picker;
mod home_shell;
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
use crate::cli::home::place::Launch;
use crate::cli::home::route::{boards, route, Boards, Needs, Routed, Unrouted, ALL, UNKNOWN};
use crate::cli::home::words::HomeWords;
use crate::cli::home::HomeError;
use crate::cli::router::{board_home, is_board_flag, FlagCapture};
use crate::homes::{self, ClientRoot};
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
use runtime::{board_background_step, run_board_loop, run_loop};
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
    // Without the program name.
    let args: Vec<S> = args.into_iter().skip(1).collect();
    // A Home may be called `capture`.
    if is_board_flag(&args) {
        return AppMode::Board;
    }
    if mode_env.is_some_and(|v| v.eq_ignore_ascii_case("capture")) {
        return AppMode::Capture;
    }
    for arg in args {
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
    // The router already refused any other argument after `capture`.
    let tail = args.iter().skip_while(|arg| *arg != "capture").skip(1);
    let flags = match quick_capture {
        true => crate::cli::router::capture_flags(tail).unwrap_or_default(),
        false => FlagCapture {
            home: board_home(args.get(1..).unwrap_or_default())?,
            state_dir: None,
        },
    };
    let state_dir = flags.state_dir.unwrap_or_else(default_state_dir);
    // A device of another machine's board opens no store of its own, not even an empty one.
    match board_of(&state_dir, flags.home, quick_capture)? {
        Whose::Own => {}
        Whose::Home(routed) => return run_elsewhere(*routed, quick_capture),
        Whose::Homes(boards, launch) => {
            return run_homes(&ClientRoot::new(&state_dir), boards, launch);
        }
        Whose::Nobodys => return Ok(()),
    }
    match quick_capture {
        true => run_capture(state_dir),
        false => run_board(),
    }
}

/// Whose board a session opens.
enum Whose {
    /// The one of this machine.
    Own,
    Home(Box<Routed>),
    /// Those of all Homes here, and the directory they are opened in.
    Homes(Boards, Option<Launch>),
    /// They were asked which, and discarded it.
    Nobodys,
}

/// Which board it is on this machine: a Home's where it joined one. A quick capture goes where the
/// directory it was opened in belongs, and asks at a terminal where that says nothing. With several
/// Homes a board opens for each, unless `TSK_HOME` names one.
fn board_of(
    state_dir: &Path,
    home: Option<String>,
    quick_capture: bool,
) -> Result<Whose, Box<dyn Error>> {
    let told = |error: HomeError| error.message().to_string();
    let root = ClientRoot::new(state_dir);
    let is_joined = root.is_joined().map_err(|error| told(error.into()))?;
    let launch = is_joined.then(Launch::here).flatten();
    let pin = homes::pinned();
    if !quick_capture {
        let all = boards(&root, home.as_deref(), pin.as_deref(), launch.as_ref()).map_err(told)?;
        if let Some(all) = all {
            return Ok(Whose::Homes(all, launch));
        }
    }
    // Each of the one there is, or of the board of this machine.
    let home = home.filter(|home| quick_capture || home != ALL);
    let find = |home: Option<String>| {
        let words = HomeWords {
            flag: home,
            ..HomeWords::default()
        };
        let needs = if quick_capture {
            Needs::Any
        } else {
            Needs::Board
        };
        route(&root, &words, pin.as_deref(), launch.clone(), needs)
    };
    let routed = match find(home) {
        Err(Unrouted::Unclear {
            homes, code, why, ..
        }) if quick_capture && io::stdin().is_terminal() && io::stdout().is_terminal() => {
            let mut said = vec![why];
            let in_repo = launch
                .as_ref()
                .is_some_and(|here| here.in_git || here.is_unclear);
            if code == UNKNOWN || (code == "home-unreadable" && in_repo) {
                said.push(home_picker::IS_TOLD.into());
            }
            match home_picker::pick(said, homes)? {
                None => return Ok(Whose::Nobodys),
                Some(offered) => {
                    let found = find(Some(offered.name.to_string()));
                    match &found {
                        Ok(Some(found)) if !home_picker::is_offered(&offered, &found.home) => {
                            return Err(home_picker::CHANGED.into());
                        }
                        _ => found,
                    }
                }
            }
        }
        routed => routed,
    };
    let routed = routed.map_err(|why| told(why.into()))?;
    Ok(routed.map_or(Whose::Own, |routed| Whose::Home(Box::new(routed))))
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
fn run_elsewhere(mut routed: Routed, quick_capture: bool) -> Result<(), Box<dyn Error>> {
    crate::scope::with_projects_elsewhere(true, || {
        let mut board = backend::open_elsewhere(&mut routed)?;
        // A quick capture is of what is selected, and somebody said for which Home. A board is not.
        if !quick_capture && routed.withheld.is_some() {
            board.backend = board.backend.beside_others();
        }
        let mut model = bootstrap::model_elsewhere(&board, !quick_capture);
        if let Some(why) = routed.withheld_from_board() {
            model.set_message(crate::ui::terminal_text(&why));
        }
        if quick_capture {
            let snapshot = board.backend.snapshot(&board.domain);
            backend::as_owner_of(&board.backend, || {
                seed_quick_capture(&mut board.domain, &mut model, &snapshot);
            });
        }
        run_board_loop(board.backend, board.domain, model, quick_capture)
    })
}

/// The boards of several Homes, in one terminal.
fn run_homes(
    root: &ClientRoot,
    boards: Boards,
    launch: Option<Launch>,
) -> Result<(), Box<dyn Error>> {
    let (first, is_all) = (boards.first, boards.is_all);
    let opening = home_shell::begin(root, boards);
    // Most often they are there by then. Any other opens behind those that are.
    let until = Instant::now() + backend::QUIET;
    let shown = opening.iter();
    for shown in shown.filter(|opening| is_all || opening.home.slot == first) {
        let left = until.saturating_duration_since(Instant::now());
        shown.backend.opened_within(left);
    }
    let env = session::SessionEnv::detect();
    let from = home_shell::AddsFrom {
        root: root.clone(),
        launch,
    };
    run_loop(|area| {
        home_shell::HomeShell::new(opening, first, is_all, &env, area).adding_from(from)
    })
}

fn run_board() -> Result<(), Box<dyn Error>> {
    let _presence = hold_board_presence(&default_state_dir());
    let (store, domain, model) = load_board()?;
    crate::git_base::remember_fetches_in(store.path());
    run_board_loop(store, domain, model, false)
}
