//! Choosing where a task runs on a board with joined machines: `e`, the page's `runs on`, the
//! palette, `!e` in quick-add, and what the start cards say.

use std::io::pipe;
use std::path::PathBuf;
use std::time::{Duration, Instant};

use crossterm::event::{KeyCode, KeyModifiers};
use ratatui_core::layout::Rect;
use serde_json::{json, Value};
use uuid::Uuid;

use super::board_envs::{add, env, linked, Board};
use tsk_tui::context::InvocationSnapshot;
use tsk_tui::dispatch::exec::{
    Connector, ExecutionRouter, LinkError, Linked, OwnerApprovals, METHODS,
};
use tsk_tui::domain::{
    AgentHost, Assignee, CleanupOutcome, Dispatch, DomainError, DomainState, EnvId, HumanStatus,
    ProvenanceOrigin, TargetEnv, TaskScope, UndoEntry,
};
use tsk_tui::linked_branches::LinkedBranches;
use tsk_tui::transport::{connect, Handler, Hello, Peer, RefuseAll, RpcError, Streams};
use tsk_tui::ui::board::{
    apply_intent, board_hit_map, resolve_board_command, BoardInputMode, BoardModel, DispatchPrompt,
    IntentOutcome, ListPickerKind, RelaunchPrompt,
};
use tsk_tui::ui::capture::CaptureField;
use tsk_tui::ui::input::BoardIntent;
use tsk_tui::ui::mouse::{left_click, map_board_mouse};
use tsk_tui::ui::render::QueueHitTarget;
use tsk_tui::worker_hub::{WorkerEvent, WorkerHub};

const WIDTHS: [u16; 3] = [40, 80, 120];
const NO_ENVIRONMENTS: &str = "no other machine has joined this board";
const ACTIVE: &str = "clean up the active dispatch before changing where this task runs";

fn project(path: &str) -> TaskScope {
    TaskScope::Project { path: path.into() }
}

/// The intent, then what the app does with a change: save it and show it.
fn act(board: &mut Board, intent: BoardIntent) -> IntentOutcome {
    let outcome = board.intent(intent);
    board.model.sync_from_domain(&board.domain);
    outcome
}

fn enter(board: &mut Board) {
    board.enter();
    board.model.sync_from_domain(&board.domain);
}

fn env_of(board: &Board, id: Uuid) -> Option<EnvId> {
    board.domain.get(id).expect("task").env.clone()
}

fn labels(board: &Board) -> Vec<String> {
    let options = board.model.visible_list_picker_options();
    options
        .into_iter()
        .map(|(_, option)| option.label)
        .collect()
}

fn commands(model: &BoardModel) -> Vec<String> {
    let commands = model.available_commands();
    commands.into_iter().map(|command| command.label).collect()
}

fn one_machine() -> (Board, Uuid) {
    let mut state = DomainState::new();
    let id = add(&mut state, "local work", project("/w/app"));
    state.set_status(id, HumanStatus::Started).expect("start");
    (Board::new(state), id)
}

fn record(env: Option<EnvId>) -> Dispatch {
    Dispatch {
        argv: vec!["pi".into()],
        worktree: "/wt".into(),
        branch: "t1".into(),
        base: None,
        base_ref: None,
        base_commit: None,
        base_remote: None,
        host: AgentHost::Herdr,
        session: "w1".into(),
        at: std::time::SystemTime::now(),
        cleaned: false,
        env,
        operation_id: None,
    }
}

#[test]
fn e_sends_the_selected_task_to_a_machine_and_ctrl_u_takes_it_back() {
    let (mut board, [here, _, far]) = linked();
    board.present(Some(&["vps-1"]));
    board.select(here);
    board.keys("e");
    assert_eq!(board.model.list_picker_kind(), Some(ListPickerKind::Env));
    assert_eq!(labels(&board), ["default (local)", "gpu offline", "vps"]);
    for width in WIDTHS {
        let text = board.text(width, 30);
        assert!(text.contains("run on"), "{width}: {text}");
        assert!(text.contains("gpu offline"), "{width}: {text}");
    }
    board.keys("vp");
    enter(&mut board);
    assert_eq!(env_of(&board, here), Some(env("vps-1")));
    assert_eq!(board.model.message(), Some("T1 runs on vps"));
    let text = board.text(80, 30);
    assert!(text.contains("└─ app · vps"), "{text}");

    act(&mut board, BoardIntent::Undo);
    assert_eq!(env_of(&board, here), None);

    // Where the project says is the default, and what the task has is under the cursor.
    board.select(far);
    board.keys("e");
    assert_eq!(labels(&board)[0], "default (gpu offline)");
    board.keys("vps");
    enter(&mut board);
    board.keys("e");
    let selected = board.model.list_picker_selected();
    assert_eq!(labels(&board)[selected], "vps");
    board.key(KeyCode::Up, KeyModifiers::NONE);
    board.key(KeyCode::Up, KeyModifiers::NONE);
    enter(&mut board);
    assert_eq!(env_of(&board, far), None);
    assert_eq!(board.model.message(), Some("T3 runs on the default"));
}

#[test]
fn a_marked_set_goes_as_one_step() {
    let (mut board, [here, there, far]) = linked();
    board.intent(BoardIntent::ToggleMarkMode);
    for id in [here, there] {
        board.select(id);
        board.intent(BoardIntent::MarkToggle);
    }
    board.keys("e");
    board.keys("gpu");
    enter(&mut board);
    assert_eq!(board.model.message(), Some("2 tasks run on gpu"));
    assert_eq!(board.model.marked_count(), 0);
    assert_eq!(env_of(&board, here), Some(env("gpu-2")));
    assert_eq!(env_of(&board, there), Some(env("gpu-2")));
    assert_eq!(env_of(&board, far), None, "not marked");
    assert!(matches!(
        board.domain.last_undo(),
        Some(UndoEntry::Batch { entries }) if entries.len() == 2
    ));
    act(&mut board, BoardIntent::Undo);
    assert_eq!(env_of(&board, here), None);
    assert_eq!(env_of(&board, there), Some(env("vps-1")));
}

#[test]
fn a_board_of_one_machine_has_nothing_to_choose() {
    let (mut board, _) = one_machine();
    assert!(!commands(&board.model).contains(&"set environment".to_string()));
    board.keys("e");
    assert_eq!(board.model.message(), Some(NO_ENVIRONMENTS));
    assert!(!board.model.list_picker_open());
    assert_eq!(board.model.input_mode(), BoardInputMode::Normal);

    board.intent(BoardIntent::OpenHelp);
    for word in ["where", "environment"] {
        let help = board.model.help_query().to_string() + word;
        for character in help.chars() {
            board.intent(BoardIntent::HelpQueryInsert(character));
        }
        let text = board.text(80, 40);
        assert!(text.contains("no shortcuts match"), "{word}: {text}");
        for _ in word.chars() {
            board.intent(BoardIntent::HelpQueryBackspace);
        }
    }

    // A task that was sent somewhere before the last link went can still come home.
    let (mut board, [here, there, far]) = linked();
    for id in ["vps-1", "gpu-2"] {
        board.domain.unregister_environment(&env(id));
    }
    board.model.sync_from_domain(&board.domain);
    board.select(here);
    assert!(!commands(&board.model).contains(&"set environment".to_string()));
    board.keys("e");
    assert_eq!(board.model.message(), Some(NO_ENVIRONMENTS));
    board.select(there);
    assert!(commands(&board.model).contains(&"set environment".to_string()));
    board.keys("e");
    assert_eq!(labels(&board), ["default (local)"]);
    enter(&mut board);
    assert_eq!(env_of(&board, there), None);
    let _ = far;
}

#[test]
fn a_linked_board_offers_the_choice_in_the_palette_and_the_help_card() {
    let (mut board, [here, ..]) = linked();
    board.select(here);
    // Chosen in the palette, it opens the picker for the selected task.
    board.intent(BoardIntent::OpenCommandPalette);
    for character in "set environment".chars() {
        board.intent(BoardIntent::CommandQueryInsert(character));
    }
    let confirm = BoardIntent::ConfirmCommand;
    let chosen = resolve_board_command(&mut board.model, confirm).expect("command");
    assert_eq!(chosen, BoardIntent::OpenEnvPicker);
    act(&mut board, chosen);
    assert_eq!(board.model.list_picker_kind(), Some(ListPickerKind::Env));
    board.keys("vps");
    enter(&mut board);
    assert_eq!(env_of(&board, here), Some(env("vps-1")));
    act(&mut board, BoardIntent::Undo);
    board.intent(BoardIntent::OpenHelp);
    for character in "where it runs".chars() {
        board.intent(BoardIntent::HelpQueryInsert(character));
    }
    for width in WIDTHS {
        let text = board.text(width, 40);
        // On the narrow frame the card's own borders are between the words.
        let row = ["e choose where", "e choose where it runs"][usize::from(width > 40)];
        assert!(text.contains(row), "{width}: {text}");
        assert!(text.contains("!e name"), "{width}: {text}");
    }

    let empty = {
        let mut state = DomainState::new();
        state
            .register_environment(&env("vps-1"), "vps")
            .expect("env");
        Board::new(state)
    };
    assert!(!commands(&empty.model).contains(&"set environment".to_string()));
}

#[test]
fn a_dispatched_task_stays_where_its_agent_is() {
    let (mut board, [here, there, _]) = linked();
    let run = board.domain.record_dispatch(here, record(None));
    run.expect("dispatch");
    board.model.sync_from_domain(&board.domain);
    board.select(here);
    board.keys("e");
    assert_eq!(board.model.message(), Some(ACTIVE));
    assert!(!board.model.list_picker_open());

    // One of a set stops it, and says which.
    board.intent(BoardIntent::ToggleMarkMode);
    for id in [there, here] {
        board.select(id);
        board.intent(BoardIntent::MarkToggle);
    }
    board.keys("e");
    let refusal = format!("T1: {ACTIVE}");
    assert_eq!(board.model.message(), Some(refusal.as_str()));
    assert_eq!(board.model.marked_count(), 2, "the marks stay");
    board.intent(BoardIntent::MarkClear);

    // Launched while the picker was open: the save refuses, whatever was chosen.
    let cleaned = CleanupOutcome::Removed;
    let done = board.domain.record_dispatch_cleaned(here, cleaned);
    done.expect("cleaned");
    board.model.sync_from_domain(&board.domain);
    board.select(here);
    board.keys("evps");
    let again = board.domain.record_dispatch(here, record(None));
    again.expect("dispatch");
    let confirm = BoardIntent::ConfirmListPicker;
    let refused = apply_intent(&mut board.domain, &mut board.model, confirm, None);
    assert_eq!(refused, Err(DomainError::ActiveDispatch(here)));
    assert_eq!(env_of(&board, here), None);
    assert!(!board.model.list_picker_open());
}

#[test]
fn the_page_footer_says_where_the_task_runs_and_changes_it() {
    let (mut board, [here, there, far]) = linked();
    board.present(Some(&["vps-1"]));
    for (id, said) in [
        (here, "runs on local ·"),
        (there, "runs on vps ·"),
        (far, "runs on gpu offline (default) ·"),
    ] {
        board.select(id);
        act(&mut board, BoardIntent::OpenTaskPage);
        for width in WIDTHS {
            let text = board.text(width, 30);
            assert!(text.contains(said), "{width}: {said}: {text}");
        }
        act(&mut board, BoardIntent::CloseLayer);
    }

    // A click opens the picker from the page, and the page shows the answer.
    board.select(here);
    act(&mut board, BoardIntent::OpenTaskPage);
    let click = |board: &Board, target: QueueHitTarget| {
        let hits = board_hit_map(Rect::new(0, 0, 80, 30), &board.model);
        let hit = hits.regions.iter().find(|hit| hit.target == target);
        let area = hit.unwrap_or_else(|| panic!("no {target:?}")).area;
        map_board_mouse(&board.model, &hits, left_click(area.x, area.y))
    };
    let opens = click(&board, QueueHitTarget::FormEnv);
    assert_eq!(opens, Some(BoardIntent::OpenEnvPicker));
    act(&mut board, BoardIntent::OpenEnvPicker);
    board.keys("vps");
    enter(&mut board);
    assert_eq!(board.model.input_mode(), BoardInputMode::TaskPage);
    assert!(board.text(80, 30).contains("runs on vps ·"));
    act(&mut board, BoardIntent::Undo);
    assert_eq!(env_of(&board, here), None);
}

/// Only where an agent is about to run on a machine that takes nothing without the owner's word.
#[test]
fn a_launch_that_the_owner_did_not_approve_says_so() {
    let mut state = DomainState::new();
    let mini = EnvId::of_device(Uuid::from_u128(7));
    state.register_environment(&mini, "mini").expect("env");
    let id = add(&mut state, "greet", project("/w/app"));
    state.set_task_env(id, Some(mini)).expect("env");
    let mut board = Board::new(state);
    let app = Some(PathBuf::from("/w/app"));
    board.model.set_selected_project(app);
    board.select(id);
    let offers = |board: &Board| commands(&board.model).contains(&"approve launch".to_string());
    assert!(!offers(&board), "nobody is assigned");
    let claude = Assignee::agent("claude");
    board.domain.assign(id, Some(claude)).expect("assign");
    board.model.sync_from_domain(&board.domain);
    assert!(offers(&board));
    act(&mut board, BoardIntent::OpenTaskPage);
    for width in WIDTHS {
        let text = board.text(width, 30);
        assert!(text.contains("needs approval"), "{width}: {text}");
    }
    act(&mut board, BoardIntent::CloseLayer);
    // Its agent runs already.
    let run = record(Some(EnvId::of_device(Uuid::from_u128(7))));
    board.domain.record_dispatch(id, run).expect("record");
    board.model.sync_from_domain(&board.domain);
    assert!(!offers(&board));
}

#[test]
fn an_edit_session_stops_at_the_field_and_keeps_its_other_drafts() {
    let (mut board, [here, ..]) = linked();
    board.select(here);
    act(&mut board, BoardIntent::OpenTaskPage);
    act(&mut board, BoardIntent::BeginEditTitle);
    board.keys("!");
    let assignee = CaptureField::Assignee;
    act(&mut board, BoardIntent::FocusFormField(assignee));
    for mode in [BoardInputMode::SelectEnv, BoardInputMode::SelectBase] {
        act(&mut board, BoardIntent::FormFocusNext);
        assert_eq!(board.model.input_mode(), mode);
    }
    for mode in [BoardInputMode::SelectEnv, BoardInputMode::EditAssignee] {
        act(&mut board, BoardIntent::FormFocusPrev);
        assert_eq!(board.model.input_mode(), mode);
    }
    act(&mut board, BoardIntent::FormFocusNext);
    enter(&mut board);
    assert_eq!(board.model.list_picker_kind(), Some(ListPickerKind::Env));
    board.keys("vps");
    enter(&mut board);
    assert_eq!(env_of(&board, here), Some(env("vps-1")), "saved at once");
    assert_eq!(board.model.input_mode(), BoardInputMode::SelectEnv);
    let task = board.domain.get(here).expect("task");
    assert_eq!(task.title, "local work", "the title is a draft still");
    act(&mut board, BoardIntent::ConfirmEdit);
    let task = board.domain.get(here).expect("task");
    assert_eq!(task.title, "local work!");
    assert_eq!(task.env, Some(env("vps-1")));

    // With one machine there is no such stop.
    let (mut board, _) = one_machine();
    act(&mut board, BoardIntent::OpenTaskPage);
    assert!(!board.text(80, 30).contains("runs on"));
    act(&mut board, BoardIntent::FocusFormField(assignee));
    act(&mut board, BoardIntent::FormFocusNext);
    assert_eq!(board.model.input_mode(), BoardInputMode::SelectBase);
    act(&mut board, BoardIntent::FormFocusPrev);
    assert_eq!(board.model.input_mode(), BoardInputMode::EditAssignee);
}

fn quick_add(board: &mut Board, line: &str) {
    quick_add_in(board, "/w/app", line);
}

fn quick_add_in(board: &mut Board, path: &str, line: &str) {
    let snapshot = InvocationSnapshot {
        default_scope: project(path),
        this_repo: None,
        title_prefill: None,
        provenance: ProvenanceOrigin::Capture,
    };
    let open = BoardIntent::OpenCapture;
    apply_intent(&mut board.domain, &mut board.model, open, Some(&snapshot)).expect("open");
    board.intent(BoardIntent::QuickAddInsertText(line.into()));
}

/// The task quick-add made last.
fn added(board: &Board) -> &tsk_tui::domain::Task {
    board.domain.tasks().last().expect("task")
}

#[test]
fn quick_add_sends_a_new_task_to_a_machine() {
    // By name in any case, or by id. The token leaves the title.
    for word in ["vps", "VPS", "vps-1"] {
        let (mut board, _) = linked();
        quick_add(&mut board, &format!("ship !e {word} it"));
        for width in WIDTHS {
            let text = board.text(width, 30);
            assert!(text.contains("add to app · vps"), "{width}: {text}");
        }
        let undo = board.domain.last_undo().cloned();
        act(&mut board, BoardIntent::QuickAddSave);
        assert_eq!(added(&board).title, "ship it");
        assert_eq!(added(&board).env, Some(env("vps-1")), "{word}");
        // The machine is part of the add, and no step of its own to undo.
        assert_eq!(board.domain.last_undo(), undo.as_ref());
    }

    // Bare, or taken back by a later bare one, the project says where.
    for line in ["ship it !e", "ship it !e vps !e", "ship it"] {
        let (mut board, _) = linked();
        quick_add(&mut board, line);
        let text = board.text(80, 30);
        assert!(text.contains("add to app "), "{line}: {text}");
        assert!(!text.contains("add to app ·"), "{line}: {text}");
        act(&mut board, BoardIntent::QuickAddSave);
        assert_eq!(added(&board).title, "ship it");
        assert_eq!(added(&board).env, None, "{line}");
    }

    // The project of another machine is there without a word about it.
    let (mut board, _) = linked();
    quick_add(&mut board, "ship it !p train");
    assert!(board.text(80, 30).contains("add to train · gpu"));

    let (mut board, _) = linked();
    quick_add(&mut board, "");
    assert!(board.text(120, 30).contains("!e environment"));
    let (mut board, _) = one_machine();
    quick_add(&mut board, "");
    assert!(!board.text(120, 30).contains("!e"));
}

#[test]
fn quick_add_keeps_a_line_that_names_no_machine() {
    let (mut board, _) = linked();
    let tasks = board.domain.tasks().len();
    let line = "ship it !e nas";
    quick_add(&mut board, line);
    for intent in [BoardIntent::QuickAddSave, BoardIntent::ExpandQuickAdd] {
        act(&mut board, intent);
        let refusal = "the board knows no environment nas";
        assert_eq!(board.model.message(), Some(refusal));
        assert_eq!(board.model.quick_add_title_value(), line);
        assert_eq!(board.model.input_mode(), BoardInputMode::QuickAdd);
    }
    assert_eq!(board.domain.tasks().len(), tasks);
}

#[test]
fn an_expanded_draft_carries_its_machine_and_can_change_it() {
    let (mut board, _) = linked();
    quick_add(&mut board, "ship it !e vps");
    act(&mut board, BoardIntent::ExpandQuickAdd);
    for width in WIDTHS {
        assert!(board.text(width, 30).contains("runs on vps ·"), "{width}");
    }
    let field = CaptureField::Env;
    act(&mut board, BoardIntent::FocusFormField(field));
    assert_eq!(board.model.input_mode(), BoardInputMode::SelectEnv);
    enter(&mut board);
    board.keys("gpu");
    enter(&mut board);
    assert_eq!(board.model.input_mode(), BoardInputMode::SelectEnv);
    assert!(board.text(80, 30).contains("runs on gpu ·"));
    let before = board.domain.tasks().len();
    act(&mut board, BoardIntent::ConfirmEdit);
    assert_eq!(board.domain.tasks().len(), before + 1);
    assert_eq!(added(&board).env, Some(env("gpu-2")));

    // Unlinked while the draft was open: nothing half-made is left behind.
    let (mut board, _) = linked();
    quick_add(&mut board, "ship it !e vps");
    act(&mut board, BoardIntent::ExpandQuickAdd);
    board.domain.unregister_environment(&env("vps-1"));
    let before = board.domain.tasks().len();
    act(&mut board, BoardIntent::ConfirmEdit);
    assert_eq!(board.domain.tasks().len(), before);
    assert!(board.model.message().is_some());
    assert!(board.model.expanded_capture_open());
}

/// A machine whose repositories have the branch `release`.
struct HasRelease;

impl Handler for HasRelease {
    fn request(&self, _: &Peer, method: &str, params: Value) -> Result<Value, RpcError> {
        assert_eq!(method, "branches");
        // Called what the board calls it: where it is there is not the board's to say.
        let project = params["ask"]["project"].as_str().expect("project");
        assert!(project.contains("tsk-no-repository-"), "{project}");
        Ok(json!({"names": ["main", "release"], "default": "main", "warning": null}))
    }
}

impl Connector for HasRelease {
    fn connect(&self, machine: &EnvId) -> Result<Linked, LinkError> {
        const WAIT: Duration = Duration::from_secs(20);
        assert_eq!(machine, &env("vps-1"), "only this one is asked");
        let (board_reads, there_writes) = pipe().expect("pipe");
        let (there_reads, board_writes) = pipe().expect("pipe");
        let hello = Hello::new(machine.clone(), &METHODS);
        std::thread::spawn(move || {
            let streams = Streams::new(there_reads, there_writes, || {});
            if let Ok(connection) = connect(streams, &hello, None, HasRelease, WAIT) {
                connection.wait();
            }
        });
        let streams = Streams::new(board_reads, board_writes, || {});
        let hello = Hello::new(env("board-9"), &[]);
        let connection = connect(streams, &hello, Some(machine), RefuseAll, WAIT);
        Ok(Linked {
            name: "vps".into(),
            link: 1,
            connection: connection.expect("connect"),
        })
    }
}

#[test]
fn a_base_is_looked_up_on_the_machine_the_line_names() {
    // A directory that is there and is no repository, whatever else this machine has.
    let name = format!("tsk-no-repository-{}", Uuid::new_v4());
    let here = std::env::temp_dir().join(name);
    std::fs::create_dir(&here).expect("directory");
    let path = here.to_str().expect("utf-8").to_string();
    let mut state = DomainState::new();
    let vps = env("vps-1");
    state.register_environment(&vps, "vps").expect("env");
    let checkout = state.add_checkout(&path, Some(&vps), "/srv/app");
    checkout.expect("checkout");
    let mut board = Board::new(state);
    let hub = WorkerHub::new();
    let router = ExecutionRouter::through(HasRelease, OwnerApprovals::new("/nonexistent", true));
    let branches = LinkedBranches::new(router, hub.waker());
    board.model.attach_linked_branches(branches);
    let line = "ship it !e vps !b release";
    quick_add_in(&mut board, &path, line);
    // The first try asks for the list, says so and keeps the line.
    act(&mut board, BoardIntent::QuickAddSave);
    let asking = "asking vps for its branches; try again in a moment";
    assert_eq!(board.model.message(), Some(asking));
    assert_eq!(board.domain.tasks().len(), 0);
    assert_eq!(board.model.input_mode(), BoardInputMode::QuickAdd);
    assert_eq!(board.model.quick_add_title_value(), line);
    let asked = Instant::now();
    while !hub.drain().contains(&WorkerEvent::BranchLookup) {
        assert!(asked.elapsed() < Duration::from_secs(20), "never listed");
        std::thread::sleep(Duration::from_millis(2));
    }
    // One more try is enough.
    act(&mut board, BoardIntent::QuickAddSave);
    assert_eq!(board.domain.tasks().len(), 1);
    assert_eq!(added(&board).base.as_deref(), Some("release"));
    assert_eq!(added(&board).env, Some(env("vps-1")));

    quick_add_in(&mut board, &path, "ship it !b missing !e vps");
    act(&mut board, BoardIntent::QuickAddSave);
    let refusal = "unknown base branch missing on vps";
    assert_eq!(board.model.message(), Some(refusal));

    // Without the machine it is a branch here, where there is no repository.
    quick_add_in(&mut board, &path, "ship it !b release");
    act(&mut board, BoardIntent::QuickAddSave);
    let said = board.model.message().expect("refused");
    assert!(!said.contains("vps"), "{said}");
    assert_eq!(board.domain.tasks().len(), 1);
    std::fs::remove_dir_all(here).expect("clean up");
}

/// Typing `!b ` for a remote machine NEVER dials or fetches branches from its runner; once a
/// save or picker has cached the machine's branches, `!b ` completes from that cache immediately.
#[test]
fn quick_add_base_completion_uses_cached_remote_branches_and_never_fetches_while_typing() {
    use std::sync::atomic::{AtomicUsize, Ordering};
    use std::sync::Arc;

    #[derive(Clone)]
    struct CountingRunner {
        calls: Arc<AtomicUsize>,
    }

    impl Handler for CountingRunner {
        fn request(&self, _: &Peer, method: &str, _params: Value) -> Result<Value, RpcError> {
            assert_eq!(method, "branches");
            self.calls.fetch_add(1, Ordering::SeqCst);
            Ok(json!({"names": ["main", "release"], "default": "main", "warning": null}))
        }
    }

    impl Connector for CountingRunner {
        fn connect(&self, machine: &EnvId) -> Result<Linked, LinkError> {
            const WAIT: Duration = Duration::from_secs(20);
            assert_eq!(machine, &env("vps-1"), "only this one is asked");
            let (board_reads, there_writes) = pipe().expect("pipe");
            let (there_reads, board_writes) = pipe().expect("pipe");
            let hello = Hello::new(machine.clone(), &METHODS);
            let handler = self.clone();
            std::thread::spawn(move || {
                let streams = Streams::new(there_reads, there_writes, || {});
                if let Ok(connection) = connect(streams, &hello, None, handler, WAIT) {
                    connection.wait();
                }
            });
            let streams = Streams::new(board_reads, board_writes, || {});
            let hello = Hello::new(env("board-9"), &[]);
            let connection = connect(streams, &hello, Some(machine), RefuseAll, WAIT);
            Ok(Linked {
                name: "vps".into(),
                link: 1,
                connection: connection.expect("connect"),
            })
        }
    }

    let mut state = DomainState::new();
    let vps = env("vps-1");
    state.register_environment(&vps, "vps").expect("env");
    let here = std::env::temp_dir().join(format!("tsk-no-repository-{}", Uuid::new_v4()));
    std::fs::create_dir(&here).expect("directory");
    let path = here.to_str().expect("utf-8").to_string();
    let checkout = state.add_checkout(&path, Some(&vps), "/srv/app");
    checkout.expect("checkout");

    let calls = Arc::new(AtomicUsize::new(0));
    let mut board = Board::new(state);
    let hub = WorkerHub::new();
    let router = ExecutionRouter::through(
        CountingRunner {
            calls: Arc::clone(&calls),
        },
        OwnerApprovals::new("/nonexistent", true),
    );
    let linked = LinkedBranches::new(router, hub.waker());
    board.model.attach_linked_branches(linked.clone());

    // Typing `!e vps !b `, `!b rel`, and `!b release` while uncached queues ZERO background
    // asks and makes ZERO runner calls.
    quick_add_in(&mut board, &path, "ship it !e vps !b ");
    assert!(board.model.quick_add_completion().is_none());
    assert!(
        !linked.has_pending_asks(),
        "typing !b must not queue a background branch ask"
    );
    assert_eq!(
        calls.load(Ordering::SeqCst),
        0,
        "typing must not dial runner"
    );
    assert!(hub.drain().is_empty(), "typing must not start a branch job");

    for character in "rel".chars() {
        board.intent(BoardIntent::QuickAddInsert(character));
    }
    assert!(board.model.quick_add_completion().is_none());
    assert!(!linked.has_pending_asks());
    assert_eq!(calls.load(Ordering::SeqCst), 0);

    for character in "ease".chars() {
        board.intent(BoardIntent::QuickAddInsert(character));
    }
    assert!(board.model.quick_add_completion().is_none());
    assert!(!linked.has_pending_asks());
    assert_eq!(calls.load(Ordering::SeqCst), 0);

    // An explicit save asks the runner once and caches the list.
    act(&mut board, BoardIntent::QuickAddSave);
    assert_eq!(
        board.model.message(),
        Some("asking vps for its branches; try again in a moment")
    );
    let asked = Instant::now();
    while !hub.drain().contains(&WorkerEvent::BranchLookup) {
        assert!(asked.elapsed() < Duration::from_secs(20), "never listed");
        std::thread::sleep(Duration::from_millis(2));
    }
    assert_eq!(calls.load(Ordering::SeqCst), 1);

    // Now that the branches are cached, typing `!e vps !b rel` completes immediately with ZERO
    // additional runner calls.
    board.intent(BoardIntent::CancelQuickAdd);
    quick_add_in(&mut board, &path, "ship it !e vps !b rel");
    let open = board.model.quick_add_completion().expect("cached list");
    assert_eq!(
        open.rows
            .iter()
            .map(|row| row.label.as_str())
            .collect::<Vec<_>>(),
        ["release"]
    );
    assert!(
        !linked.has_pending_asks(),
        "cached completion must not queue a background branch ask"
    );
    assert_eq!(
        calls.load(Ordering::SeqCst),
        1,
        "cached completion must not dial runner again"
    );
    board.intent(BoardIntent::ExpandQuickAdd);
    assert_eq!(
        board.model.quick_add_title_value(),
        "ship it !e vps !b release "
    );
    act(&mut board, BoardIntent::QuickAddSave);
    assert_eq!(added(&board).title, "ship it");
    assert_eq!(added(&board).base.as_deref(), Some("release"));

    std::fs::remove_dir_all(here).expect("clean up");
}

/// On a board with joined machines, lone `!` includes `!e machine`, `!e` completes a unique
/// display name, and duplicate display names insert their unique environment IDs so save succeeds.
#[test]
fn quick_add_token_list_completes_joined_machine_and_disambiguates_duplicate_names() {
    let (mut board, _) = linked();
    quick_add(&mut board, "ship it !");
    let tokens: Vec<&str> = board
        .model
        .quick_add_completion()
        .expect("token list")
        .rows
        .iter()
        .map(|row| row.label.as_str())
        .collect();
    assert!(
        tokens.contains(&"!e machine"),
        "joined board must offer !e machine: {tokens:?}"
    );
    board.intent(BoardIntent::CancelQuickAdd);
    board.intent(BoardIntent::CancelQuickAdd);

    // Complete `!e v` -> `vps`, preview updates to `add to app · vps`, Enter saves on `vps-1`.
    quick_add(&mut board, "ship it !e v");
    let open = board.model.quick_add_completion().expect("env list");
    assert_eq!(
        open.rows
            .iter()
            .map(|row| row.label.as_str())
            .collect::<Vec<_>>(),
        ["vps"]
    );
    board.intent(BoardIntent::ExpandQuickAdd);
    assert_eq!(board.model.quick_add_title_value(), "ship it !e vps ");
    assert!(board.text(80, 30).contains("add to app · vps"));
    act(&mut board, BoardIntent::QuickAddSave);
    assert_eq!(added(&board).title, "ship it");
    assert_eq!(added(&board).env, Some(env("vps-1")));

    // Two machines sharing the display name `build` insert their unique IDs (`build-1`, `build-2`),
    // even when typing the full ambiguous word `!e build`.
    board
        .domain
        .register_environment(&env("build-1"), "build")
        .expect("build-1");
    board
        .domain
        .register_environment(&env("build-2"), "build")
        .expect("build-2");
    board.model.sync_from_domain(&board.domain);
    quick_add(&mut board, "ship it !e build");
    let open = board
        .model
        .quick_add_completion()
        .expect("full ambiguous name must keep list open");
    let pairs: Vec<(&str, &str)> = open
        .rows
        .iter()
        .map(|row| (row.label.as_str(), row.detail.as_str()))
        .collect();
    assert_eq!(pairs, [("build", "build-1"), ("build", "build-2")]);
    board.intent(BoardIntent::ExpandQuickAdd);
    assert_eq!(board.model.quick_add_title_value(), "ship it !e build-1 ");
    act(&mut board, BoardIntent::QuickAddSave);
    assert_eq!(added(&board).title, "ship it");
    assert_eq!(added(&board).env, Some(env("build-1")));

    // ID-vs-name collision (F-5): env A has id="build", name="alpha"; env B has id="build-2",
    // name="build". `find_environment("build")` is Ambiguous, so `!e build` must offer `build-2`
    // (NOT bare `build`) and save on `build-2`.
    let (mut collision, _) = linked();
    collision
        .domain
        .register_environment(&env("build"), "alpha")
        .expect("env A");
    collision
        .domain
        .register_environment(&env("build-2"), "build")
        .expect("env B");
    collision.model.sync_from_domain(&collision.domain);
    quick_add(&mut collision, "ship it !e build");
    let open = collision
        .model
        .quick_add_completion()
        .expect("id-vs-name collision keeps list open");
    let pairs: Vec<(&str, &str)> = open
        .rows
        .iter()
        .map(|row| (row.label.as_str(), row.detail.as_str()))
        .collect();
    assert_eq!(pairs, [("build", "build-2")]);
    collision.intent(BoardIntent::ExpandQuickAdd);
    assert_eq!(
        collision.model.quick_add_title_value(),
        "ship it !e build-2 "
    );
    act(&mut collision, BoardIntent::QuickAddSave);
    assert_eq!(added(&collision).title, "ship it");
    assert_eq!(added(&collision).env, Some(env("build-2")));

    // Unsaveable collision (F-5): env A has id="build", name="build"; env B has id="build-2",
    // name="build". Neither A's name nor its id resolves uniquely, so A is omitted while B still
    // completes to `build-2`.
    let (mut unsaveable, _) = linked();
    unsaveable
        .domain
        .register_environment(&env("build"), "build")
        .expect("env A");
    unsaveable
        .domain
        .register_environment(&env("build-2"), "build")
        .expect("env B");
    unsaveable.model.sync_from_domain(&unsaveable.domain);
    quick_add(&mut unsaveable, "ship it !e build");
    let open = unsaveable
        .model
        .quick_add_completion()
        .expect("only saveable build-2 offered");
    let pairs: Vec<(&str, &str)> = open
        .rows
        .iter()
        .map(|row| (row.label.as_str(), row.detail.as_str()))
        .collect();
    assert_eq!(pairs, [("build", "build-2")]);
    unsaveable.intent(BoardIntent::ExpandQuickAdd);
    assert_eq!(
        unsaveable.model.quick_add_title_value(),
        "ship it !e build-2 "
    );
    act(&mut unsaveable, BoardIntent::QuickAddSave);
    assert_eq!(added(&unsaveable).env, Some(env("build-2")));

    // Sync selection preservation (V3-R1): when `build-2` is uniquely named `build` and
    // highlighted under `!e bu`, a newly joined `build-1` also named `build` switches both rows
    // to ID insertion; selection must remain on `build-2` (index 1), not reset to `build-1`.
    let (mut sync_board, _) = linked();
    sync_board
        .domain
        .register_environment(&env("build-2"), "build")
        .expect("build-2");
    sync_board.model.sync_from_domain(&sync_board.domain);
    quick_add(&mut sync_board, "ship it !e bu");
    let before_sync = sync_board
        .model
        .quick_add_completion()
        .expect("single build row");
    assert_eq!(before_sync.selected, 0);
    assert_eq!(before_sync.rows[0].label, "build");
    sync_board
        .domain
        .register_environment(&env("build-1"), "build")
        .expect("build-1");
    sync_board.model.sync_from_domain(&sync_board.domain);
    let after_sync = sync_board
        .model
        .quick_add_completion()
        .expect("both build rows after sync");
    let pairs: Vec<(&str, &str)> = after_sync
        .rows
        .iter()
        .map(|row| (row.label.as_str(), row.detail.as_str()))
        .collect();
    assert_eq!(pairs, [("build", "build-1"), ("build", "build-2")]);
    assert_eq!(
        after_sync.selected, 1,
        "sync must keep selection on build-2 via stable env identity"
    );
    sync_board.intent(BoardIntent::ExpandQuickAdd);
    assert_eq!(
        sync_board.model.quick_add_title_value(),
        "ship it !e build-2 "
    );
    act(&mut sync_board, BoardIntent::QuickAddSave);
    assert_eq!(added(&sync_board).env, Some(env("build-2")));

    // Case-sensitive ID validation on auto-close (V3-R2): `!e BUILD-2` is rejected by
    // `find_environment` (IDs require lowercase ASCII), so the list stays open and `Tab` corrects
    // it to `build-2`; whereas `!e VPS` resolves the unique display name and still auto-closes.
    quick_add(&mut sync_board, "ship it !e BUILD-2");
    let upper = sync_board
        .model
        .quick_add_completion()
        .expect("invalid uppercase env id must keep completion open");
    assert_eq!(upper.rows.len(), 1);
    assert_eq!(
        (upper.rows[0].label.as_str(), upper.rows[0].detail.as_str()),
        ("build", "build-2")
    );
    sync_board.intent(BoardIntent::ExpandQuickAdd);
    assert_eq!(
        sync_board.model.quick_add_title_value(),
        "ship it !e build-2 "
    );
    act(&mut sync_board, BoardIntent::QuickAddSave);
    assert_eq!(added(&sync_board).env, Some(env("build-2")));

    quick_add(&mut sync_board, "ship it !e VPS");
    assert!(
        sync_board.model.quick_add_completion().is_none(),
        "valid case-insensitive unique display name !e VPS must still auto-close"
    );
    act(&mut sync_board, BoardIntent::QuickAddSave);
    assert_eq!(added(&sync_board).env, Some(env("vps-1")));
}

#[test]
fn a_relaunch_card_says_which_machine_it_is_for() {
    let card = |board: &mut Board, on: TargetEnv| {
        let prompt = RelaunchPrompt {
            task_id: Uuid::from_u128(1),
            number: 1,
            any_status: false,
            assignee: "pi".into(),
            worktree: PathBuf::from("/wt").display().to_string(),
            env: on,
        };
        let prompt = DispatchPrompt::relaunch(prompt);
        board.model.begin_dispatch_prompt(prompt);
        WIDTHS.map(|width| board.text(width, 30))
    };
    let (mut board, _) = linked();
    for text in card(&mut board, TargetEnv::Remote(env("vps-1"))) {
        assert!(text.contains("runs on vps"), "{text}");
    }
    for text in card(&mut board, TargetEnv::Local) {
        assert!(text.contains("runs on local"), "{text}");
    }
    let both = TargetEnv::Ambiguous(vec![env("gpu-2"), env("vps-1")]);
    for text in card(&mut board, both) {
        assert!(text.contains("runs on gpu or vps"), "{text}");
    }
    let (mut board, _) = one_machine();
    for text in card(&mut board, TargetEnv::Local) {
        assert!(!text.contains("runs on"), "{text}");
    }
}
