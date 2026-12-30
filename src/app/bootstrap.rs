use crate::app::backend::{as_owner_of, BoardBackend, BoardElsewhere, RemoteBoardBackend};
use crate::context::{build_snapshot, InvocationSnapshot, RawHostContext};
use crate::domain::DomainState;
use crate::store::{default_state_dir, TaskStore};
use crate::ui::board::{apply_intent, BoardModel};
use crate::ui::capture::CaptureField;
use crate::ui::input::BoardIntent;
use std::env;
use std::error::Error;
use std::path::{Path, PathBuf};

/// The invocation snapshot, its default destination rewritten to the stored project it
/// aliases (`/tmp/repo` for a launch from `/private/tmp/repo`). Board open, the quick-capture
/// popup, and the board's quick add all take their snapshot from here.
pub fn load_snapshot(state: &DomainState) -> InvocationSnapshot {
    let mut snapshot = launch_snapshot();
    crate::repository::adopt_project(&mut snapshot, state);
    snapshot
}

/// What this process was started from, as its environment and directory say.
pub(in crate::app) fn launch_snapshot() -> InvocationSnapshot {
    let raw = RawHostContext::from_env();
    let cwd = env::current_dir().unwrap_or_else(|_| PathBuf::from("."));
    build_snapshot(&raw, cwd)
}

/// Load store + snapshot into domain and board view-model (no TTY).
pub fn load_board() -> Result<(TaskStore, DomainState, BoardModel), Box<dyn Error>> {
    load_board_inner(default_state_dir(), true)
}

/// Load store + snapshot for the quick-capture popup (no TTY).
pub fn load_board_for_quick_capture() -> Result<(TaskStore, DomainState, BoardModel), Box<dyn Error>>
{
    load_board_inner(default_state_dir(), false)
}

pub(in crate::app) fn load_board_inner(
    state_dir: PathBuf,
    full_board_open: bool,
) -> Result<(TaskStore, DomainState, BoardModel), Box<dyn Error>> {
    let store = TaskStore::new(state_dir.clone());
    if full_board_open {
        seed_full_board_files_without_blocking_open(&store);
        seed_notices_without_blocking_open(&store);
    }
    let state = store.load()?;
    let snapshot = load_snapshot(&state);
    let mut model = BoardModel::from_domain_for_snapshot(&state, &snapshot);
    // One read of `config.toml` for every setting the open needs.
    let config = crate::agents::ConfigDocument::read(&state_dir);
    let (profiles, profiles_error) = match config.agent_profiles() {
        Ok(profiles) => {
            model.set_agent_profiles(&profiles);
            (profiles, None)
        }
        Err(error) => (
            crate::agents::AgentProfiles::default(),
            Some(error.to_string()),
        ),
    };
    // `[board] me`: how your handle reads on this board. The board renders on this thread.
    let owner = config.owner_name(&profiles);
    crate::domain::set_owner_name(owner.name);
    // A bad `[board]` opens the board at the built-in layout; a profile error, which
    // blocks assigning, keeps the status row.
    let board_error = match config.board_defaults() {
        Ok(defaults) => {
            model.set_layout_defaults(defaults);
            None
        }
        Err(error) => Some(error.to_string()),
    };
    let backup_error = if full_board_open {
        crate::backup::after_open(&state_dir);
        // Shown on every full open until the target succeeds; nothing is marked shown, so a
        // profile or `[board]` error that wins the row this time loses nothing.
        crate::backup::failure_message(&state_dir)
    } else {
        None
    };
    // The first-backup suggestion is recorded as shown, so it is taken only when nothing
    // else wants the status row.
    let message = profiles_error
        .or(board_error)
        .or(owner.error)
        .or(backup_error)
        .or_else(|| {
            let tasks = state
                .tasks()
                .iter()
                .filter(|task| !task.is_notice() && !task.soft_deleted)
                .count();
            full_board_open
                .then(|| crate::backup::take_backup_nudge(&state_dir, tasks))
                .flatten()
        });
    if let Some(message) = message {
        model.set_message(message);
    }
    if full_board_open {
        model.offer_launch_card(&state, &snapshot);
        let check = crate::update::UpdateCheck::new(&state_dir, env!("CARGO_PKG_VERSION"));
        model.set_update_notice(check.poll(crate::update::unix_now()).flatten());
        model.set_update_check(Some(check));
    }
    Ok((store, state, model))
}

fn seed_full_board_files_without_blocking_open(store: &TaskStore) {
    let _ = crate::agents::seed_on_open(store.path());
}

fn seed_notices_without_blocking_open(store: &TaskStore) {
    let announcement_fresh = crate::announcements::is_fresh_install(store);
    let _ = crate::guides::seed_on_open(store);
    let _ = crate::announcements::seed_on_open(store, announcement_fresh);
}

pub(in crate::app) fn record_notice_dismissals_without_blocking_persist(
    store: &dyn BoardBackend,
    domain: &DomainState,
) {
    // The board's own machine records what it saves for another one.
    if let Some(store) = store.local_store() {
        let _ = crate::delivery::record_dismissed_notices(store, domain.tasks());
    }
}

/// The view-model of a board on another machine. Nothing is seeded, backed up or written: all
/// that belongs to the machine with the store.
pub(in crate::app) fn model_elsewhere(board: &BoardElsewhere, full_board_open: bool) -> BoardModel {
    model_of(&board.backend, &board.domain, full_board_open)
}

/// [`model_elsewhere`] for the board `domain` of `backend`.
pub(in crate::app) fn model_of(
    backend: &RemoteBoardBackend,
    domain: &DomainState,
    full_board_open: bool,
) -> BoardModel {
    as_owner_of(backend, || read_model_of(backend, domain, full_board_open))
}

fn read_model_of(
    backend: &RemoteBoardBackend,
    domain: &DomainState,
    full_board_open: bool,
) -> BoardModel {
    let snapshot = backend.snapshot(domain);
    let mut model = BoardModel::from_domain_for_snapshot(domain, &snapshot);
    backend.adopt_settings(&mut model);
    // How a board is laid out is this machine's own.
    match crate::agents::ConfigDocument::read(backend.machine_dir()).board_defaults() {
        Ok(defaults) => model.set_layout_defaults(defaults),
        Err(error) => model.set_message(error.to_string()),
    }
    if full_board_open {
        model.offer_launch_card(domain, &snapshot);
        let check =
            crate::update::UpdateCheck::new(backend.machine_dir(), env!("CARGO_PKG_VERSION"));
        model.set_update_notice(check.poll(crate::update::unix_now()).flatten());
        model.set_update_check(Some(check));
    }
    model
}

/// Load store + context into a board view-model (no TTY).
pub fn load_board_model() -> Result<BoardModel, Box<dyn Error>> {
    let (_store, _state, model) = load_board()?;
    Ok(model)
}

/// Seed the quick-capture session onto the expanded quick-add page.
///
/// These are the same intents the board routes for `+` then `Tab`, plus one: `OpenCapture`
/// stages the line from the invocation snapshot (scope and selected-text prefill) and
/// `ExpandQuickAdd` lifts it onto the task page with Notes focused, then `FocusFormField`
/// moves the cursor to Title so a name can be typed immediately. Neither of the first two
/// intents has a failure mode; their Results exist for the mutating arms the shared reducer
/// serves.
pub fn seed_quick_capture(
    domain: &mut DomainState,
    model: &mut BoardModel,
    snapshot: &InvocationSnapshot,
) {
    let _ = apply_intent(domain, model, BoardIntent::OpenCapture, Some(snapshot));
    let _ = apply_intent(domain, model, BoardIntent::ExpandQuickAdd, None);
    let _ = apply_intent(
        domain,
        model,
        BoardIntent::FocusFormField(CaptureField::Title),
        None,
    );
}

/// Whether the quick-capture popup session has ended: the draft is gone because a save
/// persisted or the user discarded it. Every other state -- editing, refusals, save
/// recovery, the retained line stash behind an expanded page -- keeps the popup open.
pub fn quick_capture_finished(model: &BoardModel) -> bool {
    !model.quick_add_open() && !model.board_form_open()
}

/// Held for the whole session, taken before the first load, so `tsk restore` refuses while
/// this process could still write back tasks the restored store no longer holds. Best effort:
/// a store that cannot take the lock still opens.
pub(in crate::app) fn hold_board_presence(state_dir: &Path) -> Option<crate::store::BoardPresence> {
    TaskStore::new(state_dir).hold_board_presence().ok()
}
