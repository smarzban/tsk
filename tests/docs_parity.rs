//! The product docs under `site/` describe what ships. These checks read the shipped
//! Markdown and compare it with the code, so a table row can no longer promise an action
//! the board does not offer (the palette listed a `Set done` that never existed).

use std::path::{Path, PathBuf};
use std::time::SystemTime;

use crossterm::event::{KeyCode, KeyEvent, KeyModifiers};
use tsk_tui::domain::{
    BlockDraft, Dispatch, DomainState, EnvId, HumanStatus, ProvenanceOrigin, TaskScope,
};
use tsk_tui::ui::board::{
    apply_intent, BoardInputMode, BoardModel, CardChoice, SyncChoice, SyncTrouble,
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
fn conflict_model() -> BoardModel {
    let mut model = BoardModel::from_tasks(Vec::new(), None);
    model.set_sync_trouble(Some(SyncTrouble {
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

/// The commands for several machines take in cli.md exactly what `tsk help` says they take.
#[test]
fn cli_md_usage_of_the_machine_commands_matches_help() {
    let doc = read_doc("cli.md");
    for verb in ["serve", "join", "sync", "runner", "approve"] {
        let section = section(&doc, &format!("## {verb}"));
        let block = section.split("```text\n").nth(1).expect("a usage block");
        let block = block.split("\n```").next().expect("its end");
        let documented: Vec<&str> = block.lines().collect();
        assert_eq!(documented, usage_of(verb), "tsk {verb}");
        // And no flag is told of beside it that the usage does not have.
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

/// What stands between single backticks in `text`, outside its code blocks.
fn backticked(text: &str) -> impl Iterator<Item = &str> {
    let prose = text.split("```").step_by(2);
    prose.flat_map(|part| part.split('`').skip(1).step_by(2))
}

/// The shipped Rust source: no test file, and of each other file what is before its tests.
fn shipped_source() -> String {
    fn read(dir: &Path, into: &mut String) {
        let entries = std::fs::read_dir(dir).unwrap_or_else(|error| panic!("{dir:?}: {error}"));
        for path in entries.map(|entry| entry.expect("entry").path()) {
            let name = path.file_name().and_then(|name| name.to_str());
            let name = name.expect("a name");
            if path.is_dir() {
                if name != "tests" {
                    read(&path, into);
                }
            } else if name.ends_with(".rs") && !name.ends_with("tests.rs") {
                let text = std::fs::read_to_string(&path).expect("read");
                into.push_str(text.split("\nmod tests {").next().expect("a part"));
            }
        }
    }
    let root = Path::new(env!("CARGO_MANIFEST_DIR"));
    let mut source = String::new();
    read(&root.join("src"), &mut source);
    for entry in std::fs::read_dir(root.join("crates")).expect("crates") {
        read(&entry.expect("entry").path().join("src"), &mut source);
    }
    source
}

/// Scripts branch on refusal codes, so each one that cli.md lists for the commands about other
/// machines is one that tsk has.
#[test]
fn cli_md_codes_about_other_machines_exist_in_the_source() {
    let doc = read_doc("cli.md");
    let source = shipped_source();
    for (heading, at_least) in [
        ("## approve", 10),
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
                source.contains(&format!("\"{code}\"")),
                "{heading} in cli.md has a code {code:?} that the source does not have"
            );
        }
    }
}
