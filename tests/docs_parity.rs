//! The product docs under `site/` describe what ships. These checks read the shipped
//! Markdown and compare it with the code, so a table row can no longer promise an action
//! the board does not offer (the palette listed a `Set done` that never existed). What's new
//! and the starter tasks are read the same way.

use std::collections::BTreeSet;
use std::path::{Path, PathBuf};
use std::time::SystemTime;

use crossterm::event::{KeyCode, KeyEvent, KeyModifiers};
use tsk_tui::domain::{
    BlockDraft, Dispatch, DomainState, EnvId, HumanStatus, ProvenanceOrigin, TaskScope,
};
use tsk_tui::ui::board::{
    apply_intent, BoardInputMode, BoardModel, CardChoice, HomeEntry, HomeStatus, SyncChoice,
    SyncTrouble,
};
use tsk_tui::ui::input::{map_key, BoardIntent};

fn docs_dir() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR")).join("site/src/content/docs/docs")
}

fn read_doc(name: &str) -> String {
    let path = docs_dir().join(name);
    std::fs::read_to_string(&path).unwrap_or_else(|error| panic!("{}: {error}", path.display()))
}

/// The rows of the first Markdown table after `heading`, as trimmed cell vectors, header
/// and separator excluded.
fn table_after(doc: &str, heading: &str) -> Vec<Vec<String>> {
    let start = doc
        .find(heading)
        .unwrap_or_else(|| panic!("heading {heading:?} missing"));
    let mut rows = Vec::new();
    let mut in_table = false;
    for line in doc[start + heading.len()..].lines() {
        let trimmed = line.trim();
        if trimmed.starts_with('|') {
            in_table = true;
            let cells: Vec<String> = trimmed
                .trim_matches('|')
                .split('|')
                .map(|cell| cell.trim().to_string())
                .collect();
            if cells
                .iter()
                .all(|cell| cell.chars().all(|c| c == '-' || c == ':'))
            {
                continue;
            }
            rows.push(cells);
        } else if in_table {
            break;
        }
    }
    assert!(rows.len() > 1, "table after {heading:?} has no rows");
    rows.remove(0);
    rows
}

/// Expand one "Available actions" cell into the palette labels it promises.
fn promised_labels(cell: &str) -> Vec<String> {
    let mut labels = Vec::new();
    for part in cell.split(',') {
        let part = part.trim().to_lowercase();
        if matches!(
            part.as_str(),
            "set assignee"
                | "set waiting on…"
                | "set base"
                | "set environment"
                | "set after (wait for)…"
                | "set project title…"
                | "settle sync conflict…"
        ) {
            labels.push(part);
        } else if let Some(rest) = part.strip_prefix("set ") {
            // "Set open/ready/started/blocked/review" is five status commands.
            for status in rest.split('/') {
                labels.push(format!("set status: {}", status.trim()));
            }
        } else {
            labels.push(part);
        }
    }
    labels
}

fn selected_model(dispatched: bool) -> BoardModel {
    let mut domain = DomainState::new();
    let id = domain
        .create_assigned(
            "palette witness",
            None,
            TaskScope::Global,
            ProvenanceOrigin::Manual,
            None,
            Some("name".into()),
        )
        .expect("seed task");
    if dispatched {
        domain
            .record_dispatch(
                id,
                Dispatch {
                    argv: vec!["agent".into()],
                    worktree: "/tmp/worktree".into(),
                    branch: "tsk/t1-palette-witness".into(),
                    base: None,
                    base_commit: None,
                    base_remote: None,
                    base_ref: None,
                    host: tsk_tui::domain::AgentHost::Herdr,
                    session: "w1".into(),
                    at: SystemTime::now(),
                    cleaned: false,
                    env: None,
                    operation_id: None,
                },
            )
            .expect("dispatch");
    }
    let model = BoardModel::from_tasks(domain.cloned_tasks(), None);
    assert!(model.selected_id().is_some(), "a task must be selected");
    model
}

/// One blocked task, selected.
fn blocked_model() -> BoardModel {
    let mut domain = DomainState::new();
    let id = domain
        .create(
            "blocked witness",
            None,
            TaskScope::Global,
            ProvenanceOrigin::Manual,
            None,
        )
        .expect("seed task");
    domain
        .block(id, BlockDraft::default(), "you")
        .expect("block");
    let model = BoardModel::from_tasks(domain.cloned_tasks(), None);
    assert!(model.selected_id().is_some(), "a task must be selected");
    model
}

/// One task, selected on a board that another machine has joined.
fn joined_model() -> BoardModel {
    let mut domain = DomainState::new();
    domain
        .create(
            "linked witness",
            None,
            TaskScope::Global,
            ProvenanceOrigin::Manual,
            None,
        )
        .expect("seed task");
    let env = EnvId::parse("devbox-1").expect("id");
    domain.register_environment(&env, "devbox").expect("link");
    let model = BoardModel::from_domain(&domain, None);
    assert!(model.selected_id().is_some(), "a task must be selected");
    model
}

/// One task, selected, whose agent is to launch on another machine without an approval so far.
/// With `marked` it is marked too.
fn unapproved_model(marked: bool) -> BoardModel {
    let mut domain = DomainState::new();
    let env = EnvId::of_device(uuid::Uuid::from_u128(1));
    domain.register_environment(&env, "devbox").expect("join");
    let path = "/w/app".to_string();
    let id = domain
        .create_assigned(
            "unapproved witness",
            None,
            TaskScope::Project { path },
            ProvenanceOrigin::Manual,
            None,
            Some("name".into()),
        )
        .expect("seed task");
    domain.set_task_env(id, Some(env)).expect("send it there");
    let mut model = BoardModel::from_domain(&domain, Some(PathBuf::from("/w/app")));
    if marked {
        for intent in [BoardIntent::ToggleMarkMode, BoardIntent::MarkToggle] {
            apply_intent(&mut domain, &mut model, intent, None).expect("mark");
        }
        assert_eq!(model.marked_count(), 1, "the task must be marked");
    }
    assert!(model.selected_id().is_some(), "a task must be selected");
    model
}

/// An empty board on a device, with a change that its Home did not take.
/// A machine with two Homes.
fn homes_model() -> BoardModel {
    let mut model = selected_model(false);
    let homes = ["personal", "work"].map(|name| HomeEntry {
        slot: uuid::Uuid::new_v4(),
        name: name.into(),
        status: HomeStatus::Online,
        waiting: 0,
    });
    model.set_homes(&homes, homes[0].slot);
    model
}

fn conflict_model() -> BoardModel {
    let mut model = BoardModel::from_tasks(Vec::new(), None);
    model.set_sync_trouble(Some(SyncTrouble {
        slot: uuid::Uuid::nil(),
        link: tsk_tui::spool::Link {
            home_id: tsk_tui::domain::EnvId::parse("studio-664a1c4a").expect("an id"),
            board_generation: uuid::Uuid::nil(),
            device_id: uuid::Uuid::nil(),
        },
        seq: 1,
        home: "studio".into(),
        is_conflict: true,
        why: "T12 was changed on both sides: title".into(),
        tasks: Vec::new(),
        can_keep_mine: true,
        gone: false,
        behind: 0,
    }));
    model
}

/// Two tasks, both marked in multi-select.
fn marked_model() -> BoardModel {
    let mut domain = DomainState::new();
    for title in ["first marked", "second marked"] {
        domain
            .create(
                title,
                None,
                TaskScope::Global,
                ProvenanceOrigin::Manual,
                None,
            )
            .expect("seed task");
    }
    let mut model = BoardModel::from_tasks(domain.cloned_tasks(), None);
    for intent in [
        BoardIntent::ToggleMarkMode,
        BoardIntent::MarkToggle,
        BoardIntent::SelectNext,
        BoardIntent::MarkToggle,
    ] {
        apply_intent(&mut domain, &mut model, intent, None).expect("mark");
    }
    assert_eq!(model.marked_count(), 2, "two tasks must be marked");
    model
}

/// A task page open with its first step under the cursor.
fn step_selected_model() -> BoardModel {
    let mut domain = DomainState::new();
    let id = domain
        .create(
            "palette step witness",
            None,
            TaskScope::Global,
            ProvenanceOrigin::Manual,
            None,
        )
        .expect("seed task");
    domain.add_step(id, "a step").expect("seed step");
    let mut model = BoardModel::from_tasks(domain.cloned_tasks(), None);
    for intent in [BoardIntent::OpenTaskPage, BoardIntent::SelectStep(0)] {
        apply_intent(&mut domain, &mut model, intent, None).expect("open the step");
    }
    model
}

fn labels(model: &BoardModel) -> Vec<String> {
    model
        .available_commands()
        .iter()
        .map(|command| command.label.to_lowercase())
        .collect()
}

#[test]
fn board_md_palette_table_matches_the_palette_catalog() {
    let doc = read_doc("board.md");
    let rows = table_after(&doc, "## Palette");

    // Three board states, one per documented condition. "Always" is checked against an
    // empty board, so a command that quietly became selection-gated fails here.
    let empty = BoardModel::from_tasks(Vec::new(), None);
    assert!(empty.selected_id().is_none());
    let always = labels(&empty);

    let mut model = selected_model(false);
    let with_selection = labels(&model);
    let with_dispatch = labels(&selected_model(true));
    let with_block = labels(&blocked_model());
    let with_marks = labels(&marked_model());
    let on_joined_board = labels(&joined_model());
    let with_unapproved = labels(&unapproved_model(false));
    let with_unapproved_marked = labels(&unapproved_model(true));
    let with_conflict = labels(&conflict_model());
    let with_homes = labels(&homes_model());

    model.begin_save_recovery("disk full");
    let recovery = labels(&model);

    let with_step = labels(&step_selected_model());

    let mut projects = BoardModel::from_tasks(Vec::new(), None);
    apply_intent(
        &mut DomainState::new(),
        &mut projects,
        BoardIntent::SelectNavTab(tsk_tui::ui::queue::NavTab::Projects),
        None,
    )
    .expect("projects view");
    let on_projects = labels(&projects);

    // A project tab: the board opened inside a project.
    let mut project_domain = DomainState::new();
    project_domain
        .create(
            "project witness",
            None,
            TaskScope::Project {
                path: "/w/p".into(),
            },
            ProvenanceOrigin::Manual,
            None,
        )
        .expect("seed project task");
    let on_project_tab = labels(&BoardModel::from_domain(
        &project_domain,
        Some(PathBuf::from("/w/p")),
    ));

    let mut documented: Vec<(String, &str)> = Vec::new();
    for row in &rows {
        let (actions, when) = (&row[0], &row[1]);
        let available = match when.as_str() {
            // The empty board is a task list with focus, so it offers the layout commands.
            "Always" | "A task list has focus" => &always,
            "A task is selected" | "An assigned task without a dispatch record is selected" => {
                &with_selection
            }
            "A task with a dispatch record is selected" => &with_dispatch,
            "A task with an open block or review is selected or marked" => &with_block,
            "Two or more tasks are marked" => &with_marks,
            "A task is selected and other machines have joined" => &on_joined_board,
            "The selected task needs your approval to launch, and no task is marked" => {
                &with_unapproved
            }
            "A change waits for you to settle it" => &with_conflict,
            "This machine has several Homes" => &with_homes,
            "A save has failed" => &recovery,
            "A task-page step is selected" => &with_step,
            "The Projects view has focus" => &on_projects,
            "A project tab or a Projects view row has focus" => &on_project_tab,
            other => panic!("unknown palette condition {other:?} in board.md"),
        };
        for label in promised_labels(actions) {
            assert!(
                available.contains(&label),
                "board.md promises palette action {label:?} ({when}), the catalog offers {available:?}"
            );
            documented.push((label, when.as_str()));
        }
    }

    // The conditions are exact: an "Always" command really is offered with nothing
    // selected, and a selection-only command really is absent from the empty board.
    for (label, when) in &documented {
        match *when {
            "A task is selected"
            | "An assigned task without a dispatch record is selected"
            | "A task with a dispatch record is selected"
            | "Two or more tasks are marked" => assert!(
                !always.contains(label),
                "{label:?} is documented as selection-only but the empty board offers it"
            ),
            "A task with an open block or review is selected or marked" => assert!(
                !with_selection.contains(label),
                "{label:?} is documented for an open block or review but a plain selection offers it"
            ),
            "This machine has several Homes" => assert!(
                !with_selection.contains(label),
                "{label:?} is documented for several Homes but a board of one offers it"
            ),
            "A task is selected and other machines have joined" => assert!(
                !with_selection.contains(label),
                "{label:?} is documented for several machines but a board of one machine offers it"
            ),
            "The selected task needs your approval to launch, and no task is marked" => {
                assert!(
                !on_joined_board.contains(label),
                "{label:?} is documented for an unapproved launch but any task on a board with other machines offers it"
                );
                assert!(
                    !with_unapproved_marked.contains(label),
                    "{label:?} is documented for no marked task but a marked one offers it"
                );
            }
            "A change waits for you to settle it" => assert!(
                !always.contains(label),
                "{label:?} is documented for a stopped change but a board without one offers it"
            ),
            "Always" => {
                assert!(
                    with_selection.contains(label),
                    "{label:?} is documented as always available but vanishes with a selection"
                );
                assert!(
                    with_step.contains(label),
                    "{label:?} is documented as always available but vanishes over a task page"
                );
            }
            "A task list has focus" => {
                assert!(
                    with_selection.contains(label),
                    "{label:?} is documented for a focused task list but vanishes with a selection"
                );
                assert!(
                    !with_step.contains(label),
                    "{label:?} is documented for a focused task list but an open task page offers it"
                );
            }
            "A task-page step is selected" => assert!(
                !with_selection.contains(label),
                "{label:?} is documented as step-only but the board selection offers it"
            ),
            "A project tab or a Projects view row has focus" => assert!(
                !always.contains(label),
                "{label:?} is documented for a project but the empty desk offers it"
            ),
            _ => {}
        }
    }

    // And the other way: every command the palette offers, in every state, is documented
    // under a condition that covers that state.
    let covers = |label: &String, states: &[&str]| {
        documented
            .iter()
            .any(|(doc_label, when)| doc_label == label && states.contains(when))
    };
    for label in &always {
        assert!(
            covers(label, &["Always", "A task list has focus"]),
            "the empty board offers {label:?} but board.md does not list it as Always"
        );
    }
    for label in &with_selection {
        assert!(
            covers(
                label,
                &[
                    "Always",
                    "A task list has focus",
                    "A task is selected",
                    "An assigned task without a dispatch record is selected"
                ]
            ),
            "a selected board offers {label:?} but board.md's table does not list it"
        );
    }
    for label in &with_dispatch {
        assert!(
            covers(
                label,
                &[
                    "Always",
                    "A task list has focus",
                    "A task is selected",
                    "A task with a dispatch record is selected"
                ]
            ),
            "a dispatched board offers {label:?} but board.md's table does not list it"
        );
    }
    for label in &with_block {
        assert!(
            covers(
                label,
                &[
                    "Always",
                    "A task list has focus",
                    "A task is selected",
                    "A task with an open block or review is selected or marked"
                ]
            ),
            "a blocked board offers {label:?} but board.md's table does not list it"
        );
    }
    for label in &on_joined_board {
        assert!(
            covers(
                label,
                &[
                    "Always",
                    "A task list has focus",
                    "A task is selected",
                    "A task is selected and other machines have joined"
                ]
            ),
            "a board with joined machines offers {label:?} but board.md's table does not list it"
        );
    }
    for label in &with_unapproved {
        assert!(
            covers(
                label,
                &[
                    "Always",
                    "A task list has focus",
                    "A task is selected",
                    "A task is selected and other machines have joined",
                    "The selected task needs your approval to launch, and no task is marked",
                    "A project tab or a Projects view row has focus"
                ]
            ),
            "an unapproved launch offers {label:?} but board.md's table does not list it"
        );
    }
    for label in &with_conflict {
        assert!(
            covers(
                label,
                &[
                    "Always",
                    "A task list has focus",
                    "A change waits for you to settle it"
                ]
            ),
            "a stopped change offers {label:?} but board.md's table does not list it"
        );
    }
    for label in &with_marks {
        assert!(
            covers(
                label,
                &[
                    "Always",
                    "A task list has focus",
                    "A task is selected",
                    "Two or more tasks are marked"
                ]
            ),
            "a marked board offers {label:?} but board.md's table does not list it"
        );
    }
    for label in &with_step {
        assert!(
            covers(
                label,
                &[
                    "Always",
                    "A task is selected",
                    "A task-page step is selected"
                ]
            ),
            "a selected task-page step offers {label:?} but board.md's table does not list it"
        );
    }
    for label in &recovery {
        assert!(
            covers(label, &["A save has failed"]),
            "save recovery offers {label:?} but board.md does not list it under a failed save"
        );
    }
}

/// The intent each documented Board-table action names. A row whose action is not listed
/// here fails the test, so a new documented chord must be classified, not skipped.
fn expected_intent(action: &str) -> Option<BoardIntent> {
    let action = action.to_lowercase();
    Some(if action.starts_with("edit title") {
        BoardIntent::BeginEditTitle
    } else if action.starts_with("start") {
        BoardIntent::PrimaryVerb
    } else if action.starts_with("set ready") {
        BoardIntent::SetStatus(HumanStatus::Ready)
    } else if action.starts_with("set open") {
        BoardIntent::Reopen
    } else if action.starts_with("mark done") {
        BoardIntent::Complete
    } else if action.starts_with("toggle blocked") {
        BoardIntent::ToggleBlock
    } else if action.starts_with("toggle review")
        || action.starts_with("review with the review card")
    {
        BoardIntent::ToggleReview
    } else if action.starts_with("delete") {
        BoardIntent::SoftDelete
    } else if action.starts_with("undo") {
        BoardIntent::Undo
    } else if action.starts_with("archive") {
        BoardIntent::File
    } else if action.starts_with("quit") {
        BoardIntent::Quit
    } else {
        return None;
    })
}

#[test]
fn keys_md_board_table_matches_the_normal_mode_keymap() {
    let doc = read_doc("keys.md");
    let rows = table_after(&doc, "## Board");
    let mut checked = 0;
    for row in rows {
        let (action, keys) = (&row[0], &row[1]);
        // Single ctrl chords are checked here against the action the row names; the
        // rest of the table is exercised by tests/v1_keymap_guard.rs.
        let Some(letter) = keys
            .split(" or ")
            .next()
            .and_then(|first| first.trim().strip_prefix("`ctrl+"))
            .and_then(|rest| rest.strip_suffix('`'))
            .filter(|letter| letter.len() == 1)
        else {
            continue;
        };
        let expected = expected_intent(action)
            .unwrap_or_else(|| panic!("keys.md row {action:?} ({keys}) is not classified"));
        let intent = map_key(
            BoardInputMode::Normal,
            KeyEvent::new(
                KeyCode::Char(letter.chars().next().unwrap()),
                KeyModifiers::CONTROL,
            ),
        );
        assert_eq!(
            intent,
            Some(expected),
            "keys.md says {keys} {action:?}, normal mode maps it to {intent:?}"
        );
        checked += 1;
    }
    assert!(
        checked >= 8,
        "expected the ctrl verbs in keys.md, checked {checked}"
    );
}

/// keys.md's editing prose: in the step editor `ctrl+d` and `ctrl+o` address the task,
/// `ctrl+x` stages the step's removal (no confirm press inside the editor), and `ctrl+a` is
/// line start like every text field (macOS terminals send Cmd+← as ctrl+a).
#[test]
fn keys_md_step_editor_chords_match_the_edit_step_keymap() {
    let doc = read_doc("keys.md");
    assert!(
        doc.contains("In the step editor, `ctrl+d` and `ctrl+o` still act on the task, and `ctrl+x` stages the step's removal until the task edit is saved."),
        "keys.md step-editor sentence changed; update this test with the code it now claims"
    );
    let chord = |letter: char| {
        map_key(
            BoardInputMode::EditStep,
            KeyEvent::new(KeyCode::Char(letter), KeyModifiers::CONTROL),
        )
    };
    assert_eq!(chord('d'), Some(BoardIntent::Complete));
    assert_eq!(chord('o'), Some(BoardIntent::Reopen));
    assert_eq!(chord('x'), Some(BoardIntent::SoftDelete));
    assert_eq!(chord('a'), Some(BoardIntent::EditMoveLineStart));
    assert_eq!(chord('n'), None, "ctrl+n is not a step-editor chord");
}

/// The sync row of keys.md's card table names each key of the sync card with what it does, and the
/// card has no other key.
#[test]
fn keys_md_sync_card_row_matches_the_card() {
    let doc = read_doc("keys.md");
    let rows = table_after(&doc, "### Decision cards");
    let row = rows.iter().find(|row| row[0].starts_with("Sync:"));
    let options = &row.expect("a row for the sync card")[1];
    let press = |code| {
        let key = KeyEvent::new(code, KeyModifiers::NONE);
        map_key(BoardInputMode::SyncCard, key)
    };
    let mut documented = Vec::new();
    for option in options.split(" · ") {
        let (key, does) = option
            .strip_prefix('`')
            .and_then(|option| option.split_once("` "))
            .unwrap_or_else(|| panic!("no key in {option:?}"));
        let (choice, intent) = match does {
            "keep mine or try again" => (SyncChoice::KeepMine, BoardIntent::SyncKeepMine),
            "drop the change" => (SyncChoice::KeepHome, BoardIntent::SyncKeepHome),
            "decide later" => (SyncChoice::Close, BoardIntent::CloseSyncCard),
            other => panic!("keys.md gives the sync card an option {other:?} that is not known"),
        };
        assert_eq!(choice.key(), key, "the card shows another key for {does:?}");
        assert_eq!(choice.intent(), intent, "the card does not {does:?}");
        let letter = key.chars().next().expect("a letter");
        assert_eq!(press(KeyCode::Char(letter)), Some(intent), "`{key}`");
        documented.push(letter);
    }
    assert_eq!(documented, ['m', 'h', 'c'], "an option is not in keys.md");
    let others = ('a'..='z').filter(|letter| !documented.contains(letter));
    for letter in others {
        assert_eq!(
            press(KeyCode::Char(letter)),
            None,
            "`{letter}` is not in keys.md"
        );
    }
    let rows = table_after(&doc, "| Sync:");
    let cancel = rows.iter().find(|row| row[0].starts_with("Cancel"));
    assert!(cancel.expect("a cancel row")[1].contains("`Esc`"));
    assert_eq!(press(KeyCode::Esc), Some(BoardIntent::CloseSyncCard));
}

/// The card of a text that was typed on a board that closed has the keys that its row names, and none
/// that discards the text by chance.
#[test]
fn keys_md_not_saved_row_matches_the_card() {
    let doc = read_doc("keys.md");
    let rows = table_after(&doc, "### Decision cards");
    let row = rows.iter().find(|row| row[0].starts_with("Not saved:"));
    let options = &row.expect("a row for the card")[1];
    assert_eq!(options, "`c` copy all of it · `Esc` discard it");
    let press = |code| {
        let key = KeyEvent::new(code, KeyModifiers::NONE);
        map_key(BoardInputMode::TypedCard, key)
    };
    assert_eq!(press(KeyCode::Char('c')), Some(BoardIntent::CopyTyped));
    assert_eq!(press(KeyCode::Esc), Some(BoardIntent::DiscardTyped));
    for letter in ('a'..='z').filter(|letter| *letter != 'c') {
        assert_eq!(press(KeyCode::Char(letter)), None, "`{letter}`");
    }
    assert_eq!(press(KeyCode::Enter), None);
}

/// The part of `doc` under `heading`, up to the next heading of the same or a higher level.
fn section<'a>(doc: &'a str, heading: &str) -> &'a str {
    let start = doc
        .find(&format!("\n{heading}\n"))
        .unwrap_or_else(|| panic!("heading {heading:?} missing"));
    let body = &doc[start + heading.len() + 2..];
    let level = heading.bytes().take_while(|byte| *byte == b'#').count();
    let end = (1..=level)
        .filter_map(|level| body.find(&format!("\n{} ", "#".repeat(level))))
        .min();
    &body[..end.unwrap_or(body.len())]
}

/// Each `usage:` line that `tsk help <verb>` prints, with its wrapped parts joined.
fn usage_of(verb: &str) -> Vec<String> {
    let output = tsk_tui::cli::run_with(["tsk", "help", verb], std::io::empty(), true);
    assert_eq!(output.code, 0, "{verb}: {}", output.stderr);
    let mut usage: Vec<String> = Vec::new();
    for line in output.stdout.lines().take_while(|line| !line.is_empty()) {
        let line = line.trim_start_matches("usage:").trim();
        match usage.last_mut() {
            Some(last) if !line.starts_with("tsk ") => *last = format!("{last} {line}"),
            _ => usage.push(line.to_string()),
        }
    }
    usage
}

/// The commands for several machines, and `project`, which says where a project is on each.
const MACHINE_COMMANDS: [&str; 7] = [
    "serve", "join", "home", "sync", "runner", "approve", "project",
];

/// The lines of the usage block under `## <verb>` in cli.md.
fn documented_usage<'a>(doc: &'a str, verb: &str) -> Vec<&'a str> {
    let section = section(doc, &format!("## {verb}"));
    let block = section.split("```text\n").nth(1).expect("a usage block");
    let block = block.split("\n```").next().expect("its end");
    block.lines().collect()
}

/// These commands take in cli.md exactly what `tsk help` says they take.
#[test]
fn cli_md_usage_of_the_machine_commands_matches_help() {
    let doc = read_doc("cli.md");
    for verb in MACHINE_COMMANDS {
        assert_eq!(documented_usage(&doc, verb), usage_of(verb), "tsk {verb}");
        // And no flag is told of beside it that the usage does not have.
        let section = section(&doc, &format!("## {verb}"));
        for flag in backticked(section).filter(|word| word.starts_with("--")) {
            let flag = flag.split([' ', '=']).next().expect("a word");
            let known = usage_of(verb).iter().any(|line| {
                line.split(|c: char| !(c.is_ascii_alphanumeric() || c == '-'))
                    .any(|word| word == flag)
            });
            assert!(known, "cli.md gives tsk {verb} a flag {flag}");
        }
    }
}

/// The action tables name the actions of the usage block, all of them and no other.
#[test]
fn cli_md_action_tables_match_the_usage() {
    let doc = read_doc("cli.md");
    for verb in ["serve", "home", "sync", "runner"] {
        let first = |words: &str| words.split_whitespace().next().map(str::to_string);
        let usage: BTreeSet<String> = documented_usage(&doc, verb)
            .iter()
            .filter_map(|line| first(line.strip_prefix(&format!("tsk {verb} "))?))
            // `tsk sync [--json]` is the command without an action.
            .filter(|word| !word.starts_with('['))
            .collect();
        let table = section(&doc, &format!("## {verb}"));
        let table = table.split("\n| Action |").nth(1).expect("an action table");
        let rows = table.lines().skip(2).take_while(|row| row.starts_with('|'));
        let actions: BTreeSet<String> = rows
            .filter_map(|row| first(backticked(row.split('|').nth(1)?).next()?))
            .collect();
        assert_eq!(actions, usage, "tsk {verb}");
    }
}

/// A value that the parser takes where the usage has `<name>`.
fn sample(name: &str) -> &'static str {
    match name {
        "<task>" => "T12",
        "<number>" => "1",
        "<n>" => "18443",
        "<name>" | "<old>" => "laptop",
        "<new>" => "work",
        "<project>" => "app",
        "<title>" => "Tools",
        "<path>" => "/tmp/app",
        "<dir>" => "/tmp/state",
        "<https-url>" | "<address>" => "https://studio.example.ts.net:18443",
        "<url>" => "https://example.test/log",
        "<git-url>" => "git@example.test:me/tsk-backup.git",
        "<when>" => "daily",
        "<version>" => "1",
        "<agent>" => "claude",
        "<skills>" => "--cli",
        "<key>" => "alt+t",
        "<target>" => "sam@studio",
        "<commit>" => "0123456789abcdef0123456789abcdef01234567",
        "<digest>" => "0123456789abcdef0123456789abcdef0123456789abcdef0123456789abcdef",
        // From RFC 8032, as not every 32 bytes are a key.
        "<owner-key>" => "d75a980182b10ab7d54bfed3c964073a0ee172f3daa62325af021a68f707511a",
        other => panic!("a command has a placeholder {other} that this test does not know"),
    }
}

/// Every command that a usage line stands for: with and without each `[…]`, and with each side of
/// each `|`. A value belongs to the flag before it.
fn invocations(usage: &str) -> Vec<Vec<String>> {
    /// Up to the `]` that ends this part, one list of alternatives for each place in it.
    fn part<'a>(words: &mut impl Iterator<Item = &'a str>) -> Vec<Vec<String>> {
        let mut places: Vec<Vec<Vec<String>>> = Vec::new();
        let mut is_or = false;
        while let Some(word) = words.next() {
            let flag = places.last_mut().and_then(|place| place.last_mut());
            let flag = flag.filter(|flag| flag.last().is_some_and(|it| it.starts_with("--")));
            if let Some(flag) = flag.filter(|_| word.starts_with('<') && !is_or) {
                flag.push(sample(word).to_string());
                continue;
            }
            let either = match word {
                "]" => break,
                "|" => {
                    is_or = true;
                    continue;
                }
                "[" => {
                    let mut either = part(words);
                    either.push(Vec::new());
                    either
                }
                word if word.starts_with('<') => vec![vec![sample(word).to_string()]],
                word => word.split('|').map(|word| vec![word.to_string()]).collect(),
            };
            match places.last_mut().filter(|_| is_or) {
                Some(before) => before.extend(either),
                None => places.push(either),
            }
            is_or = false;
        }
        places.iter().fold(vec![Vec::new()], |begun, either| {
            let all = begun.iter().flat_map(|begin| {
                let rest = either.iter();
                rest.map(move |rest| [begin.as_slice(), rest].concat())
            });
            all.collect()
        })
    }
    let spaced = usage.replace('[', " [ ").replace(']', " ] ");
    part(&mut spaced.split_whitespace())
}

/// What the parser of the command in `args` says to it. Nothing is run.
fn parse(args: &[String]) -> Result<(), String> {
    use tsk_tui::cli::{approve, home, join, parser, runner, serve};
    match args[1].as_str() {
        "serve" => serve::parse(args).map(drop),
        "join" => join::parse(args).map(drop),
        "home" => home::names::parse(args).map(drop),
        "sync" => home::sync::parse(args).map(drop),
        "runner" => runner::parse(args).map(drop),
        "approve" => approve::parse(args).map(drop),
        "project" => parser::parse_flag_project(args).map(drop),
        other => panic!("no parser for {other}"),
    }
}

/// The parsers themselves take every command that the usage in cli.md stands for.
#[test]
fn cli_md_usage_of_the_machine_commands_is_taken_by_the_parsers() {
    let doc = read_doc("cli.md");
    for verb in MACHINE_COMMANDS {
        for line in documented_usage(&doc, verb) {
            let has = |args: &[String], flag: &str| args.iter().any(|arg| arg == flag);
            let all = invocations(line);
            // `--compact` is told of as a flag that goes with `--json`.
            let all = all
                .iter()
                .filter(|args| !has(args, "--compact") || has(args, "--json"));
            for args in all {
                assert_eq!(parse(args), Ok(()), "{line}\n{}", args.join(" "));
            }
        }
    }
}

/// The test above would see a command that is not one: the parsers refuse what is not theirs.
#[test]
fn the_parsers_refuse_what_no_usage_has() {
    let args = |line: &str| invocations(line).remove(0);
    for line in [
        "tsk serve share",
        "tsk sync settle <number> --keep-mine",
        "tsk runner share",
        "tsk project rename <name> <title>",
        "tsk serve devices --runner",
        "tsk serve pair --name <name> --stdio",
        "tsk serve revoke <name> --json",
        "tsk sync status --keep-mine",
        "tsk runner enroll --host herdr",
        "tsk project link <name> --clear",
        "tsk approve <task> --head <commit>",
        "tsk approve <task> --withdraw --confirm <digest>",
        "tsk serve pair --name <name> --role bogus",
        "tsk approve <task> --merge --pr <number> --head <commit> --method bogus",
        "tsk runner start --host bogus",
    ] {
        assert!(parse(&args(line)).is_err(), "{line}");
    }
    let doc = read_doc("cli.md");
    for verb in MACHINE_COMMANDS {
        for line in documented_usage(&doc, verb) {
            let mut args = args(line);
            args.push("--bogus".into());
            assert!(parse(&args).is_err(), "{}", args.join(" "));
        }
    }
    let of = |line| -> BTreeSet<String> {
        let all = invocations(line).into_iter();
        all.map(|args| args.join(" ")).collect()
    };
    assert_eq!(
        of("x [--b c|d]"),
        BTreeSet::from(["x --b c", "x --b d", "x"].map(str::to_string))
    );
    assert_eq!(
        of("x --a | --b"),
        BTreeSet::from(["x --a", "x --b"].map(str::to_string))
    );
}

/// The arguments of `command` as a shell takes them, with a value for each `<name>`.
fn typed(command: &str) -> Vec<String> {
    let mut args = Vec::new();
    for (at, part) in command.split('"').enumerate() {
        if at % 2 == 1 {
            args.push(part.to_string());
            continue;
        }
        args.extend(part.split_whitespace().map(|word| {
            let Some((before, rest)) = word.split_once('<') else {
                return word.to_string();
            };
            let (name, after) = rest.split_once('>').expect("the end of a placeholder");
            format!("{before}{}{after}", sample(&format!("<{name}>")))
        }));
    }
    args
}

/// Whether tsk takes `command` as it stands: its parser does, and nothing that it needs is
/// missing. Nothing is run. A verb whose parser is its own is held to what `tsk help` says of it.
fn takes(command: &str) -> Result<(), String> {
    use tsk_tui::cli::{list, parser, router};
    let args = typed(command);
    let needs = |has_all: bool| {
        has_all
            .then_some(())
            .ok_or("something is missing".to_string())
    };
    if router::route(&args, None) == router::Surface::Usage {
        return Err("no such command".into());
    }
    match args.get(1).map_or("", String::as_str) {
        "" | "--help" => Ok(()),
        "help" => {
            let output = tsk_tui::cli::run_with(&args, std::io::empty(), true);
            needs(output.code == 0)
        }
        "add" => parser::parse_flag_add(&args).and_then(|it| needs(it.title.is_some())),
        "edit" => {
            parser::parse_flag_edit(&args).and_then(|it| needs(it.task.is_some() && args.len() > 3))
        }
        "status" => parser::parse_flag_status(&args)
            .and_then(|it| needs(it.task.is_some() && it.status.is_some())),
        "steps" => parser::parse_flag_steps(&args)
            .and_then(|it| needs(it.task.is_some() && it.action.is_some())),
        "artifacts" => parser::parse_flag_artifacts(&args).map(drop),
        "list" => list::parse(&args).map(drop),
        verb @ ("backup" | "restore" | "setup" | "update" | "guide") => {
            let usage = usage_of(verb);
            // Under the usage of `setup` stands what `<skills>` is.
            let lines = usage
                .iter()
                .filter_map(|line| line.split(" <skills>:").next());
            needs(lines.flat_map(invocations).any(|known| known == args))
        }
        _ => parse(&args),
    }
}

/// The `tsk` commands in `text`: between backticks, and the lines of its code blocks.
fn cited(text: &str) -> Vec<&str> {
    let blocks = text.split("```").skip(1).step_by(2);
    let lines = blocks.flat_map(str::lines).map(str::trim);
    let all = backticked(text).chain(lines);
    all.filter(|it| *it == "tsk" || it.starts_with("tsk "))
        .collect()
}

/// The notice of the release with several machines and Homes.
const MACHINES_NOTICE: u64 = 9;

/// Whoever types a command of a notice or a starter task gets no usage error for it.
#[test]
fn whats_new_and_the_starter_tasks_cite_commands_that_tsk_takes() {
    let entries = tsk_tui::announcements::catalog().expect("the catalog");
    // The notices before this one are out already, and name some verbs alone.
    let entries = entries.iter().filter(|entry| entry.id >= MACHINES_NOTICE);
    let mut commands: Vec<&str> = entries.flat_map(|entry| cited(&entry.notes)).collect();
    assert!(commands.len() > 10, "What's new: {commands:?}");
    for guide in &tsk_tui::guides::CATALOG {
        commands.extend(cited(guide.notes));
        // A step is one line without backticks: the command, then where to type it.
        for (step, _) in guide.steps {
            let Some(command) = step.strip_prefix("Run ") else {
                assert!(!step.contains("tsk "), "{step}");
                continue;
            };
            let ends = [" in another terminal", " on it"];
            let command = ends.iter().find_map(|end| command.strip_suffix(end));
            commands.push(command.unwrap_or_else(|| panic!("where does it end: {step}")));
        }
    }
    for command in commands {
        assert_eq!(takes(command), Ok(()), "{command}");
    }
}

/// The test above would see a command that is not one.
#[test]
fn a_cited_command_that_tsk_does_not_take_is_seen() {
    for command in [
        "tsk sync resolve",
        "tsk sync resolve 5",
        "tsk sync resolve --keep-mine",
        "tsk home",
        "tsk runner",
        "tsk serve",
        "tsk serve pair --name laptop --role boss",
        "tsk join",
        "tsk join <address> --house work",
        "tsk approve",
        "tsk list --all-houses",
        "tsk add",
        "tsk edit",
        "tsk edit T12",
        "tsk edit T12 --environment devbox",
        "tsk status T12",
        "tsk status T12 begun",
        "tsk steps T12",
        "tsk artifacts",
        "tsk backup set-up",
        "tsk backup add",
        "tsk restore --bogus",
        "tsk setup nobody",
        "tsk update now",
        "tsk guide everything",
        "tsk help everything",
        "tsk --halp",
        "tsk begin",
    ] {
        assert!(takes(command).is_err(), "{command}");
    }
    assert_eq!(
        cited("`tsk home`, `tsk-backup`\n```\ntsk list\n```\n`e`"),
        ["tsk home", "tsk list"]
    );
    assert_eq!(
        typed("tsk add -t \"Try it\" T<n>"),
        ["tsk", "add", "-t", "Try it", "T18443"]
    );
}

/// The notice names what the palette has, by the names it has there.
#[test]
fn whats_new_about_several_machines_names_real_palette_commands() {
    let entries = tsk_tui::announcements::catalog().expect("the catalog");
    let entry = entries.iter().find(|entry| entry.id == MACHINES_NOTICE);
    let notes = &entry.expect("its entry").notes;
    let named: Vec<&str> = notes.split("**").skip(1).step_by(2).collect();
    assert_eq!(named.len(), 2, "{named:?}");
    let offered = [conflict_model(), unapproved_model(false)];
    let offered: BTreeSet<String> = offered.iter().flat_map(labels).collect();
    for label in named {
        assert!(offered.contains(label), "{label} is not in {offered:?}");
    }
    assert!(notes.contains("`all` lists their tasks together"));
    assert!(notes.contains("`!p`") && notes.contains("`!w`"));
    let link = "Changelog: https://github.com/smarzban/tsk/blob/main/CHANGELOG.md";
    assert!(notes.ends_with(link));
}

/// The multi-env starter task names only real palette commands inline.
#[test]
fn multi_env_guide_names_real_palette_commands() {
    let guide = tsk_tui::guides::CATALOG
        .iter()
        .find(|guide| guide.catalog_id == "guide.environments")
        .expect("guide.environments");
    // Section headings stand on their own lines; inline **bold** spans name palette commands.
    let inline_bold: Vec<&str> = guide
        .notes
        .lines()
        .filter(|line| !(line.starts_with("**") && line.ends_with("**")))
        .flat_map(|line| line.split("**").skip(1).step_by(2))
        .collect();
    assert_eq!(inline_bold.len(), 2, "{inline_bold:?}");
    let offered = [conflict_model(), unapproved_model(false)];
    let offered: BTreeSet<String> = offered.iter().flat_map(labels).collect();
    for label in inline_bold {
        assert!(offered.contains(label), "{label} is not in {offered:?}");
    }
}

/// What stands between single backticks in `text`, outside its code blocks.
fn backticked(text: &str) -> impl Iterator<Item = &str> {
    let prose = text.split("```").step_by(2);
    prose.flat_map(|part| part.split('`').skip(1).step_by(2))
}

/// Whether `line` says that what comes after it is built for tests alone.
fn is_for_tests(line: &str) -> bool {
    let line = line.trim();
    line == "#[cfg(test)]"
        || line.starts_with("#[cfg(all(test,")
        || line == r#"#[cfg(any(test, feature = "test-support"))]"#
}

/// `text` without each item that is built for tests alone, and the names of the modules among
/// those that are in files of their own. rustfmt puts the end of an item at the indent of its start.
fn without_tests(text: &str) -> (String, Vec<String>) {
    let (mut shipped, mut modules) = (String::new(), Vec::new());
    let mut lines = text.lines();
    while let Some(line) = lines.next() {
        if !is_for_tests(line) {
            shipped.push_str(line);
            shipped.push('\n');
            continue;
        }
        let indent = line.len() - line.trim_start().len();
        let mut has_body = false;
        for line in lines.by_ref() {
            let item = line.trim();
            let is_at_start = line.len() - line.trim_start().len() == indent;
            if item.is_empty() || !is_at_start || item.starts_with("//") || item.starts_with("#[") {
                continue;
            }
            let module = item.split_once("mod ").map(|(_, name)| name);
            modules.extend(
                module
                    .and_then(|name| name.strip_suffix(';'))
                    .map(str::to_string),
            );
            // Within a body only its brace counts: a raw string there may begin at the margin.
            if item.ends_with([';', ',', '}']) && (!has_body || item.starts_with('}')) {
                break;
            }
            has_body |= item.ends_with('{');
        }
    }
    (shipped, modules)
}

/// `text` without its comments. What looks like one within a string or a character is none.
fn without_comments(text: &str) -> String {
    /// How long the string, character or comment at the start of `rest` is, and whether it is a
    /// comment. `None` when none begins there.
    fn token(rest: &str, after_word: bool) -> Option<(usize, bool)> {
        let until = |end: &str, from: usize| {
            let found = rest[from..].find(end);
            found.map_or(rest.len(), |at| from + at + end.len())
        };
        if rest.starts_with("//") {
            return Some((rest.find('\n').unwrap_or(rest.len()), true));
        }
        if rest.starts_with("/*") {
            return Some((until("*/", 2), true));
        }
        if !after_word {
            let raw = rest.strip_prefix('b').unwrap_or(rest);
            if let Some(raw) = raw.strip_prefix('r') {
                let hashes = raw.bytes().take_while(|byte| *byte == b'#').count();
                if raw[hashes..].starts_with('"') {
                    let begin = rest.len() - raw.len() + hashes + 1;
                    return Some((until(&format!("\"{}", "#".repeat(hashes)), begin), false));
                }
            }
        }
        let quote = rest.chars().next().filter(|c| matches!(c, '"' | '\''))?;
        let mut inside = rest.char_indices().skip(1);
        // `'a` is a lifetime and no character, unless a quote comes right after it.
        if quote == '\'' && !rest[1..].starts_with('\\') && rest.chars().nth(2) != Some('\'') {
            return None;
        }
        while let Some((at, c)) = inside.next() {
            match c {
                '\\' => drop(inside.next()),
                c if c == quote => return Some((at + 1, false)),
                _ => {}
            }
        }
        Some((rest.len(), false))
    }
    let (mut kept, mut rest) = (String::new(), text);
    while let Some(c) = rest.chars().next() {
        let after_word = kept.ends_with(|c: char| c.is_alphanumeric() || c == '_');
        let (length, is_comment) = token(rest, after_word).unwrap_or((c.len_utf8(), false));
        if !is_comment {
            kept.push_str(&rest[..length]);
        }
        rest = &rest[length..];
    }
    kept
}

/// The Rust source that ships: nothing that is built for tests alone, no comment, and not the
/// help texts, which tell of a code and do not make it. One text for each module, named by its path
/// in this repository.
fn shipped_source() -> Vec<(PathBuf, String)> {
    fn rust_files(dir: &Path, into: &mut Vec<PathBuf>) {
        let entries = std::fs::read_dir(dir).unwrap_or_else(|error| panic!("{dir:?}: {error}"));
        for path in entries.map(|entry| entry.expect("entry").path()) {
            if path.is_dir() {
                rust_files(&path, into);
            } else if path.extension().is_some_and(|extension| extension == "rs") {
                into.push(path);
            }
        }
    }
    let root = Path::new(env!("CARGO_MANIFEST_DIR"));
    let mut files = Vec::new();
    rust_files(&root.join("src"), &mut files);
    for entry in std::fs::read_dir(root.join("crates")).expect("crates") {
        rust_files(&entry.expect("entry").path().join("src"), &mut files);
    }
    let (mut shipped, mut for_tests) = (Vec::new(), Vec::new());
    for file in files {
        let text = std::fs::read_to_string(&file).expect("read");
        let (text, modules) = without_tests(&text);
        // `a/b.rs` and `a/b/mod.rs` are both the module `a/b`, and what they declare is below it.
        let module = match file.file_stem().and_then(|stem| stem.to_str()) {
            Some("mod" | "lib" | "main") => file.parent().expect("a directory").to_path_buf(),
            _ => file.with_extension(""),
        };
        for_tests.extend(modules.iter().map(|name| module.join(name)));
        shipped.push((module, text));
    }
    shipped.retain(|(module, _)| !for_tests.iter().any(|test| module.starts_with(test)));
    let help = root.join("crates/tsk-cli/src/cli/presenter");
    shipped.retain(|(module, _)| {
        let name = module.file_name().and_then(|name| name.to_str());
        module.parent() != Some(&help) || !name.is_some_and(|name| name.starts_with("help"))
    });
    let at_home = |module: PathBuf| match module.strip_prefix(root) {
        Ok(module) => module.to_path_buf(),
        Err(_) => module,
    };
    let source: Vec<(PathBuf, String)> = shipped
        .into_iter()
        .map(|(module, text)| (at_home(module), without_comments(&text)))
        .collect();
    for (module, text) in &source {
        assert!(
            !text.contains("#[test]"),
            "a test in {module:?} is taken for code that ships"
        );
    }
    source
}

/// A literal that only a test has never stands in for one that ships.
#[test]
fn shipped_source_has_nothing_that_is_built_for_tests_alone() {
    let (shipped, modules) = without_tests(
        r#"
const SHIPS: &str = "ships";
#[cfg(test)]
#[path = "elsewhere.rs"]
mod testing;
#[cfg(test)]
mod named_tests {
    const TEXT: &str = r"
at the margin,
";
    const CODE: &str = "in-a-module";
}
impl Thing {
    #[cfg(any(test, feature = "test-support"))]
    pub fn probe(
        &self,
    ) -> &str {
        "in-a-function"
    }

    fn also(&self) -> &str {
        "ships too"
    }
}
#[cfg(all(test, unix))]
mod unix {
    const CODE: &str = "on-unix";
}
#[cfg(any(windows, test))]
const EITHER: &str = "either";
"#,
    );
    assert_eq!(modules, ["testing"]);
    for ships in ["\"ships\"", "\"ships too\"", "\"either\""] {
        assert!(shipped.contains(ships), "{ships}: {shipped}");
    }
    for test in ["in-a-module", "in-a-function", "on-unix"] {
        assert!(!shipped.contains(test), "{test}: {shipped}");
    }
}

/// A literal in a comment never stands in for one in the code, and `//` in a string is no comment.
#[test]
fn shipped_source_has_no_comments() {
    let shipped = without_comments(
        r##"
/// "doc-comment-code"
// "comment-only-code"
const URL: &str = "https://a-url"; // "trailing-code"
const RAW: &str = r#"a "quoted" // in-a-raw-string"#;
/* "block-comment-code" */
fn first<'a>(text: &'a str) -> bool { text.starts_with('"') } // "after-a-quote"
const ESCAPED: &str = "\"// escaped"; const LAST: (char, &str) = ('\'', "last-code");
"##,
    );
    for code in [
        "https://a-url",
        "// in-a-raw-string\"#",
        "// escaped\"",
        "starts_with('\"')",
        "\"last-code\"",
    ] {
        assert!(shipped.contains(code), "{code}: {shipped}");
    }
    for comment in [
        "doc-comment-code",
        "comment-only-code",
        "trailing-code",
        "block-comment-code",
        "after-a-quote",
    ] {
        assert!(!shipped.contains(comment), "{comment}: {shipped}");
    }
}

/// Scripts branch on refusal codes, so each one that cli.md lists for the commands about other
/// machines is one that tsk has.
#[test]
fn cli_md_codes_about_other_machines_exist_in_the_source() {
    let doc = read_doc("cli.md");
    let source = shipped_source();
    let is_in = |text: &str, code: &str| text.contains(&format!("\"{code}\""));
    for (heading, at_least) in [
        ("## Which Home", 7),
        ("## approve", 10),
        ("### Title", 3),
        ("### On this machine", 5),
        ("## serve", 11),
        ("## join", 15),
        ("## sync", 10),
        ("## runner", 18),
        ("### Codes about other machines", 15),
        ("### Codes on a device", 15),
    ] {
        let mut codes = Vec::new();
        let tables = section(&doc, heading).split("\n| Code |").skip(1);
        for table in tables {
            let rows = table.lines().skip(2).take_while(|row| row.starts_with('|'));
            for row in rows {
                let cell = row.trim_start_matches('|').split('|').next();
                codes.extend(backticked(cell.expect("a cell")));
            }
        }
        assert!(
            codes.len() >= at_least,
            "{heading}: only {} codes were found",
            codes.len()
        );
        for code in codes {
            assert!(
                source.iter().any(|(_, text)| is_in(text, code)),
                "{heading} in cli.md has a code {code:?} that the source does not have"
            );
        }
    }
    // The table of all commands says the codes in prose, beside flags and names of commands. These
    // two are looked for where they are made: other commands have some of the same.
    let dispatch = "crates/tsk-dispatch/src/dispatch/error";
    let status = "crates/tsk-cli/src/cli/status";
    let rows = table_after(&doc, "Branch on the code");
    for (command, made_in, at_least) in [
        ("`status … started`", &[dispatch, status][..], 15),
        ("`dispatch`", &[dispatch][..], 18),
    ] {
        let made_in: Vec<&str> = made_in
            .iter()
            .map(|place| {
                let module = source.iter().find(|(module, _)| module == Path::new(place));
                &*module.unwrap_or_else(|| panic!("no module {place}")).1
            })
            .collect();
        let row = rows.iter().find(|row| row[0] == command);
        let row = row.unwrap_or_else(|| panic!("no row for {command}"));
        let codes = backticked(&row[1]).filter(|word| word.contains('-') && !word.starts_with('-'));
        let codes: Vec<&str> = codes.collect();
        assert!(codes.len() >= at_least, "{command}: only {codes:?}");
        for code in codes {
            assert!(
                made_in.iter().any(|text| is_in(text, code)),
                "cli.md gives {command} a code {code:?} that it does not refuse with"
            );
        }
    }
}
