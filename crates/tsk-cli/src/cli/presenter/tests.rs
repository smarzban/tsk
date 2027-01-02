use super::help::{append_usage_wrapped, group, HelpDoc};
use super::list_json::{
    last_closed_json, reply_json, BlockJson, DispatchJson, ReviewJson, NESTED_FIELDS,
};
use super::*;
use crate::dispatch::{
    BranchCleanup, CheckoutSource, CleanupResult, WorkspaceCleanup, WorktreeCleanup,
};
use crate::domain::CheckoutMode;
use std::path::PathBuf;

#[test]
fn dispatch_refusal_lists_use_host_neutral_codes() {
    for (verb, output, codes) in [
        (
            "dispatch",
            dispatch_help(),
            &[
                "no-host",
                "host-failed",
                "assignee-not-agent",
                "[dispatch] worktrees",
                "[project.\"<path>\"] worktrees",
                "prompt, prompt_append",
            ][..],
        ),
        ("status", status_help(), &["host-failed"][..]),
        ("clean", clean_help(), &["host-failed"][..]),
    ] {
        let text = output.stdout;
        for code in codes {
            assert!(text.contains(code), "{verb} help lacks {code}:\n{text}");
        }
        for old in ["not-in-herdr", "herdr-failed"] {
            assert!(
                !text.contains(old),
                "{verb} help still lists {old}:\n{text}"
            );
        }
    }
}

/// Every key an object can print is one `--fields` takes inside it, and no other.
#[test]
fn nested_fields_are_the_keys_each_object_prints() {
    use crate::domain::{AgentHost, Block, BlockKind, BlockOn, Dispatch, Resolution};
    use std::collections::BTreeSet;
    use std::time::SystemTime;

    let now = SystemTime::now();
    let record = |kind: BlockKind| Block {
        id: None,
        kind,
        why: Some("why".into()),
        needs: Some("needs".into()),
        options: vec!["a".into()],
        done: Some("done".into()),
        checks: Vec::new(),
        next: Some("next".into()),
        round: 1,
        on: BlockOn::You,
        by: "claude".into(),
        at: now,
        edited_at: Some(now),
        replies: Vec::new(),
        closed_at: None,
        closed_by: None,
        resolution: None,
    };
    let closed = |kind: BlockKind| Block {
        closed_at: Some(now),
        closed_by: Some("you".into()),
        resolution: Some(Resolution::Approved),
        ..record(kind)
    };
    let dispatch = Dispatch {
        argv: vec!["claude".into()],
        worktree: "/tmp/w".into(),
        branch: "tsk/t12".into(),
        base: Some("main".into()),
        base_ref: Some("refs/heads/main".into()),
        base_commit: Some("0123".into()),
        base_remote: Some("origin".into()),
        host: AgentHost::Herdr,
        session: "w1".into(),
        at: now,
        cleaned: true,
        env: None,
        operation_id: None,
    };
    let keys = |values: Vec<serde_json::Value>| -> BTreeSet<String> {
        values
            .iter()
            .flat_map(|value| value.as_object().expect("object").keys().cloned())
            .collect()
    };
    let printed = [
        (
            "block",
            keys(vec![serde_json::to_value(BlockJson::from(&record(
                BlockKind::Blocked,
            )))
            .unwrap()]),
        ),
        (
            "review",
            keys(vec![serde_json::to_value(ReviewJson::from(&record(
                BlockKind::Review,
            )))
            .unwrap()]),
        ),
        (
            "last_closed",
            keys(
                [BlockKind::Blocked, BlockKind::Review]
                    .map(|kind| last_closed_json(&[closed(kind)]).expect("closed"))
                    .to_vec(),
            ),
        ),
        (
            "dispatch",
            keys(vec![
                serde_json::to_value(DispatchJson::from(&dispatch)).unwrap()
            ]),
        ),
    ];
    assert_eq!(printed.len(), NESTED_FIELDS.len());
    for ((name, printed), (parent, listed)) in printed.iter().zip(NESTED_FIELDS) {
        assert_eq!(*name, parent);
        let listed: BTreeSet<String> = listed.iter().map(|key| key.to_string()).collect();
        assert_eq!(*printed, listed, "{parent}");
    }
}

fn preview_of_t12() -> crate::dispatch::PromptPreview {
    crate::dispatch::PromptPreview {
        number: 12,
        assignee: "claude".into(),
        argv: vec!["claude".into(), "prompt text".into()],
        env_names: vec!["TSK_AGENT".into()],
        worktree: None,
        worktree_source: crate::dispatch::WorktreeSource::Default,
        checkout: CheckoutMode::Worktree,
        checkout_source: CheckoutSource::Default,
        predicted: false,
        cleaned: false,
        desk: false,
    }
}

#[test]
fn prompt_preview_names_the_checkout_and_what_decided_it() {
    use CheckoutMode::{Branch, Worktree};
    let shown = |checkout, checkout_source, predicted, cleaned| {
        prompt_preview(crate::dispatch::PromptPreview {
            worktree: Some("/code/app".into()),
            checkout,
            checkout_source,
            predicted,
            cleaned,
            ..preview_of_t12()
        })
        .stdout
    };
    for (checkout, source, line) in [
        (
            Branch,
            CheckoutSource::Task,
            "checkout: branch (from the task)\n",
        ),
        (
            Worktree,
            CheckoutSource::Default,
            "checkout: worktree (default)\n",
        ),
        (
            Branch,
            CheckoutSource::Dispatch,
            "checkout: branch (from [dispatch] checkout)\n",
        ),
        (
            Worktree,
            CheckoutSource::Project,
            "checkout: worktree (from [project] checkout)\n",
        ),
        (
            Branch,
            CheckoutSource::Profile,
            "checkout: branch (from [agent.claude] checkout)\n",
        ),
    ] {
        let first = shown(checkout, source, true, false);
        assert!(first.contains(line), "{first}");
        // What is there already was decided when it was launched.
        let live = shown(checkout, source, false, false);
        assert!(!live.contains("checkout:"), "{live}");
    }
    let again = shown(Branch, CheckoutSource::Dispatch, true, true);
    assert!(
        again.contains(
            "worktree: /code/app (the project folder)\n\
             previous dispatch was cleaned: --again goes back to the recorded branch\n"
        ),
        "{again}"
    );
    let live = shown(Branch, CheckoutSource::Default, false, false);
    assert!(
        live.contains("worktree: /code/app (the project folder)\nprompt:\n"),
        "{live}"
    );
}

#[test]
fn prompt_preview_prints_worktree_line_and_source_note() {
    use crate::dispatch::WorktreeSource;
    let preview = |worktree: Option<&str>, worktree_source, predicted, cleaned, desk| {
        prompt_preview(crate::dispatch::PromptPreview {
            worktree: worktree.map(str::to_string),
            worktree_source,
            predicted,
            cleaned,
            desk,
            ..preview_of_t12()
        })
        .stdout
    };
    let default_predicted = preview(
        Some("/state/worktrees/app/tsk-t12"),
        WorktreeSource::Default,
        true,
        false,
        false,
    );
    assert!(
        default_predicted.contains(
            "worktree: /state/worktrees/app/tsk-t12 (default; set [dispatch] or [project] worktrees in config.toml)\nnot dispatched yet:"
        ),
        "{default_predicted}"
    );
    let dispatch_cleaned = preview(
        Some("/wt/app/tsk-t12"),
        WorktreeSource::Dispatch,
        true,
        true,
        false,
    );
    assert!(
        dispatch_cleaned.contains(
            "worktree: /wt/app/tsk-t12 (from [dispatch] worktrees)\nprevious dispatch was cleaned: --again recreates the worktree here on the recorded branch\nprompt:\n"
        ),
        "{dispatch_cleaned}"
    );
    let project_predicted = preview(
        Some("/proj-wt/app/tsk-t12"),
        WorktreeSource::Project,
        true,
        false,
        false,
    );
    assert!(
        project_predicted.contains(
            "worktree: /proj-wt/app/tsk-t12 (from [project] worktrees)\nnot dispatched yet:"
        ),
        "{project_predicted}"
    );
    let active = preview(
        Some("/kept/t12"),
        WorktreeSource::Project,
        false,
        false,
        false,
    );
    assert!(
        active.contains("worktree: /kept/t12\nprompt:\n"),
        "{active}"
    );
    let desk = preview(None, WorktreeSource::Default, false, false, true);
    assert!(!desk.contains("worktree:"), "{desk}");
    assert!(desk.contains("desk task:"), "{desk}");
}

/// A reply or feedback entry that went out on its own carries `sent: true`, like
/// `edited: true`; one that did not leaves both off. Deleted entries stay out.
#[test]
fn reply_json_marks_sent_entries_and_omits_the_rest() {
    use crate::domain::{Block, BlockDraft, Reply, OWNER};
    let at = std::time::SystemTime::UNIX_EPOCH;
    let entry = |text: &str, edited, deleted, sent| Reply {
        id: None,
        by: OWNER.into(),
        at,
        text: text.into(),
        edited,
        deleted,
        sent,
    };
    let mut block = Block::open(BlockDraft::default(), "claude", at);
    block.replies = vec![
        entry("use postgres", false, false, true),
        entry("add an index", true, false, false),
        entry("scratch that", false, true, true),
    ];
    let json = serde_json::to_value(reply_json(&block)).expect("encode");
    assert_eq!(
        json,
        serde_json::json!([
            {"at": [0, 0], "by": OWNER, "text": "use postgres", "sent": true},
            {"at": [0, 0], "by": OWNER, "text": "add an index", "edited": true},
        ])
    );
}

#[test]
fn help_doc_wraps_hangs_aligns_per_group_and_omits_empty_sections() {
    let output = HelpDoc {
        usage: vec!["tsk example <very-long-operand> [--another-option]".into()],
        purpose: "A purpose that is deliberately long enough to wrap beneath the usage line while remaining easy to scan in the reference output.".into(),
        groups: vec![
            group("Scope", &[("-p <project>", "select a project")]),
            group("Filters", &[("-x", "short option"), ("--long-filter", "a long option whose explanation wraps with a hanging indent beneath the text column")]),
            group("Empty", &[]),
        ],
        examples: Vec::new(),
        refusals: Vec::new(),
        exit: "0 completed · 2 usage, nothing persisted".into(),
    }
    .render();

    assert!(output.lines().all(|line| line.len() <= 80));
    assert!(output.lines().all(|line| line == line.trim_end()));
    assert!(output.find("Scope").unwrap() < output.find("Filters").unwrap());
    assert!(!output.contains("Empty\n"));
    assert!(!output.contains("Examples:"));
    assert!(!output.contains("Refusals (exit 1):"));
    let lines = output.lines().collect::<Vec<_>>();
    let long_index = lines
        .iter()
        .position(|line| line.contains("--long-filter"))
        .unwrap();
    let short = lines.iter().find(|line| line.contains("-x")).unwrap();
    let long = lines[long_index];
    let text_column = long.find("a long option").unwrap();
    assert_eq!(short.find("short option"), Some(text_column));
    assert!(lines[long_index + 1].starts_with(&" ".repeat(text_column)));

    let mut usage = String::new();
    append_usage_wrapped(
        &mut usage,
        "usage: ",
        "       ",
        "tsk setup [herdr | agents | claude | pi | omp | cursor | grok | codex | opencode | --skill-dir <path>] [--yes]",
        80,
    );
    assert_eq!(
        usage,
        "usage: tsk setup\n       [herdr | agents | claude | pi | omp | cursor | grok | codex | opencode | --skill-dir <path>]\n       [--yes]\n"
    );
    assert!(usage.lines().all(|line| line == line.trim_end()));

    let mut alternatives = String::new();
    append_usage_wrapped(
        &mut alternatives,
        "usage: ",
        "       ",
        "tsk pick alpha | beta | gamma [--long argument]",
        28,
    );
    assert_eq!(
        alternatives,
        "usage: tsk pick\n       alpha | beta | gamma\n       [--long argument]\n"
    );
}

#[test]
fn clean_output_names_every_resource_in_human_and_json_forms() {
    let result = CleanupResult {
        remote: None,
        warning: None,
        workspace_warning: None,
        branch_reason: Some(crate::dispatch::BranchRetentionReason::NotMerged),
        number: 12,
        title: "finished".into(),
        worktree_path: "/tmp/task-12".into(),
        branch_name: "tsk/t12-finished".into(),
        workspace_id: "w12".into(),
        worktree: WorktreeCleanup::Removed,
        branch: BranchCleanup::Kept,
        workspace: WorkspaceCleanup::Removed,
        base: Some("origin/main".into()),
    };
    let human = cleaned(result.clone(), false);
    assert_eq!(
        human.stdout,
        "cleaned T12: worktree /tmp/task-12 (removed), branch tsk/t12-finished (kept, not merged into origin/main; squash-merged? delete by hand), workspace w12 (removed)\n"
    );
    let json = cleaned(result, true);
    let value: serde_json::Value = serde_json::from_str(json.stdout.trim()).unwrap();
    assert_eq!(value["number"], 12);
    assert_eq!(value["worktree"]["outcome"], "removed");
    assert_eq!(value["branch"]["outcome"], "kept");
    assert_eq!(
        value["branch"]["reason"],
        "not merged into origin/main; squash-merged? delete by hand"
    );
    assert_eq!(value["workspace"]["outcome"], "removed");
}

/// A workspace an earlier refused cleanup closed reads as already closed, never kept.
#[test]
fn clean_output_says_an_already_closed_workspace_is_gone() {
    let result = CleanupResult {
        remote: None,
        warning: None,
        workspace_warning: None,
        branch_reason: None,
        number: 12,
        title: "finished".into(),
        worktree_path: "/tmp/task-12".into(),
        branch_name: "tsk/t12-finished".into(),
        workspace_id: "w12".into(),
        worktree: WorktreeCleanup::Removed,
        branch: BranchCleanup::Removed,
        workspace: WorkspaceCleanup::Missing,
        base: Some("origin/main".into()),
    };
    let human = cleaned(result.clone(), false);
    assert!(
        human.stdout.ends_with("workspace w12 (already closed)\n"),
        "{}",
        human.stdout
    );
    let json = cleaned(result, true);
    let value: serde_json::Value = serde_json::from_str(json.stdout.trim()).unwrap();
    assert_eq!(value["workspace"]["outcome"], "missing");
}

#[test]
fn setup_usage_error_keeps_its_two_lines() {
    let output = setup_error(crate::setup_agent::USAGE, 2);
    assert_eq!(
        output.stderr,
        format!("tsk setup: {}\n", crate::setup_agent::USAGE)
    );
    assert!(!output.stderr.contains("\\u{000a}"));
}

#[test]
fn herdr_setup_errors_keep_herdr_line_breaks_and_escape_the_rest() {
    let output = setup_herdr_error(
        "herdr config check failed: bad\u{1b}]0;evil\n  herdr config reset-keys  ...",
        1,
    );
    assert_eq!(
        output.stderr,
        "tsk setup: herdr config check failed: bad\\u{001b}]0;evil\n  herdr config reset-keys  ...\n"
    );
}

#[test]
fn user_text_in_setup_errors_cannot_forge_a_line_break() {
    let output = setup_error("skill dir /tmp/a\nspoof is a symlink\u{1b}]0;x", 1);
    assert_eq!(
        output.stderr,
        "tsk setup: skill dir /tmp/a\\u{000a}spoof is a symlink\\u{001b}]0;x\n"
    );
}

#[test]
fn setup_prints_indented_label_rows_and_one_reload_line() {
    let output = setup(crate::setup::SetupResult {
        binary: PathBuf::from("/home/box/.local/bin/tsk"),
        root: PathBuf::from("/home/box/.config/herdr/tsk-plugins/c578550bfb36dea8"),
        backup: Some(PathBuf::from(
            "/home/box/.config/herdr/config.toml.tsk-backup-20260912-143022",
        )),
        declined_conflicts: false,
        shortcuts: vec![
            ("prefix+t".to_string(), "board"),
            ("prefix+a".to_string(), "quick capture"),
        ],
    });
    assert_eq!(
        output.stdout,
        "    Config backup:\n        /home/box/.config/herdr/config.toml.tsk-backup-20260912-143022\n    Shortcuts:      prefix+t board, prefix+a quick capture\n\nReload Herdr (herdr server reload-config) or restart it to apply the shortcuts.\n"
    );
    assert_eq!(output.code, 0);
}

#[test]
fn setup_omits_absent_backup_and_names_declined_conflicts_on_their_own_line() {
    let output = setup(crate::setup::SetupResult {
        binary: PathBuf::from("/home/box/.local/bin/tsk"),
        root: PathBuf::from("/home/box/.config/herdr/tsk-plugins/c578550bfb36dea8"),
        backup: None,
        declined_conflicts: true,
        shortcuts: vec![
            ("prefix+t".to_string(), "board"),
            ("prefix+a".to_string(), "quick capture"),
        ],
    });
    assert!(!output.stdout.contains("Config backup:"));
    assert!(output
        .stdout
        .contains(
            "    Shortcuts:      prefix+t board, prefix+a quick capture\nDeclined conflicts were left unchanged.\n"
        ));
}

#[test]
fn setup_reports_the_keys_the_commands_are_actually_on() {
    let output = setup(crate::setup::SetupResult {
        binary: PathBuf::from("/home/box/.local/bin/tsk"),
        root: PathBuf::from("/home/box/.config/herdr/tsk-plugins/c578550bfb36dea8"),
        backup: None,
        declined_conflicts: false,
        shortcuts: vec![
            ("prefix+b / prefix+t".to_string(), "board"),
            ("prefix+a".to_string(), "quick capture"),
        ],
    });
    assert!(output
        .stdout
        .contains("    Shortcuts:      prefix+b / prefix+t board, prefix+a quick capture\n"));
}

#[test]
fn setup_with_nothing_bound_says_so_instead_of_dropping_the_row() {
    let output = setup(crate::setup::SetupResult {
        binary: PathBuf::from("/home/box/.local/bin/tsk"),
        root: PathBuf::from("/home/box/.config/herdr/tsk-plugins/c578550bfb36dea8"),
        backup: None,
        declined_conflicts: true,
        shortcuts: Vec::new(),
    });
    assert!(output
        .stdout
        .contains("    Shortcuts:      none bound\nDeclined conflicts were left unchanged.\n"));
}

#[test]
fn setup_agent_written_escapes_the_printed_path() {
    let outcome = crate::setup_agent::InstallOutcome {
        root: PathBuf::from("/home/box/.claude/skills\u{001b}]0;x\u{0007}"),
        written: vec![("tsk-cli", false), ("tsk-coordinator", false)],
        missing: Vec::new(),
    };
    let output = setup_agent_written(&crate::setup_agent::Target::Claude, &outcome, false, false);
    assert!(!output.stdout.contains('\u{001b}'), "{:?}", output.stdout);
    assert!(!output.stdout.contains('\u{0007}'), "{:?}", output.stdout);
    assert!(output
        .stdout
        .ends_with("/skills\\u{001b}]0;x\\u{0007}  (tsk-cli, tsk-coordinator)\n"));
}

#[test]
fn setup_agent_batch_prints_padded_rows_for_each_outcome() {
    let result = crate::setup_agent::BatchResult {
        applied: vec![(
            "pi".into(),
            crate::setup_agent::InstallOutcome {
                root: PathBuf::from("/home/box/.pi/agent/skills"),
                written: vec![("tsk-cli", false)],
                missing: vec!["tsk-coordinator"],
            },
        )],
        skipped_current: vec!["cursor".into()],
        not_installed: vec!["omp".into()],
        blocked: vec!["grok".into()],
        declined: false,
        none_detected: false,
    };
    let output = setup_agent_batch(result, false, true);
    assert_eq!(
        output.stdout,
        "    pi       /home/box/.pi/agent/skills  (tsk-cli)\n    cursor   current\n    omp      not installed\n    grok     blocked (symlink)\n"
    );
    assert!(output
        .stderr
        .starts_with("hint: add tsk-coordinator with --coordinator, or both skills with --all\n"));
}

#[test]
fn setup_agent_batch_escapes_control_characters_in_skill_paths() {
    let result = crate::setup_agent::BatchResult {
        applied: vec![(
            "cursor".into(),
            crate::setup_agent::InstallOutcome {
                root: PathBuf::from("/home/box/.cursor/skills\u{1b}]0;x\u{7}"),
                written: vec![("tsk-cli", false)],
                missing: Vec::new(),
            },
        )],
        skipped_current: Vec::new(),
        not_installed: Vec::new(),
        blocked: Vec::new(),
        declined: false,
        none_detected: false,
    };
    let output = setup_agent_batch(result, false, false);
    assert!(!output.stdout.contains('\u{1b}'), "{:?}", output.stdout);
    assert!(!output.stdout.contains('\u{7}'), "{:?}", output.stdout);
    assert!(output.stdout.contains("\\u{001b}]0;x\\u{0007}"));
    assert!(output.stdout.contains("cursor"));
}

#[test]
fn cleaned_presenter_notes_retained_branch_with_no_recorded_base() {
    let result = CleanupResult {
        number: 1,
        title: "legacy".into(),
        worktree_path: "/tmp/worktree".into(),
        branch_name: "tsk/t1-legacy".into(),
        base: None,
        remote: None,
        workspace_id: "w9".into(),
        worktree: WorktreeCleanup::Removed,
        branch: BranchCleanup::Kept,
        branch_reason: Some(crate::dispatch::BranchRetentionReason::NoRecordedBase),
        workspace: WorkspaceCleanup::Removed,
        warning: None,
        workspace_warning: None,
    };
    let shown = cleaned(result, false).stdout;
    assert!(
        shown.contains("(kept, no recorded base; branch retained)"),
        "{shown}"
    );
}

#[test]
fn cleaned_presenter_joins_fetch_and_workspace_warnings_on_one_line() {
    let result = CleanupResult {
        number: 1,
        title: "converged".into(),
        worktree_path: "/tmp/worktree".into(),
        branch_name: "tsk/t1".into(),
        base: Some("main".into()),
        remote: None,
        workspace_id: "w9".into(),
        worktree: WorktreeCleanup::Missing,
        branch: BranchCleanup::Kept,
        branch_reason: None,
        workspace: WorkspaceCleanup::Kept,
        warning: Some("could not fetch origin".into()),
        workspace_warning: Some("could not close workspace w9: herdr is not running".into()),
    };
    let human = cleaned(result, false);
    assert!(
        human.stdout.starts_with(
            "warning: could not fetch origin; could not close workspace w9: herdr is not \
             running\n"
        ),
        "{}",
        human.stdout
    );
}
