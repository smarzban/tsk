use std::io::Cursor;
use std::process::Command;

use tsk_tui::cli::run_with;

fn help(args: &[&str]) -> tsk_tui::cli::CliOutput {
    run_with(args, Cursor::new(Vec::<u8>::new()), true)
}

fn executable(args: &[&str]) -> std::process::Output {
    Command::new(env!("CARGO_BIN_EXE_tsk"))
        .args(args)
        .output()
        .expect("run tsk")
}

/// Each heading is a whole line (`usage:` starts one), found in this order.
fn assert_sections_in_order(output: &str, headings: &[&str]) {
    let lines: Vec<&str> = output.lines().collect();
    let mut previous = 0;
    for heading in headings {
        let position = lines[previous..]
            .iter()
            .position(|line| {
                line == heading || (*heading == "usage:" && line.starts_with("usage: "))
            })
            .unwrap_or_else(|| panic!("help should contain {heading:?} after the prior section"));
        previous += position;
    }
    assert!(
        lines.contains(&"Exit:"),
        "help should contain an exit section"
    );
}

macro_rules! verb_help_test {
    ($name:ident, [$($arg:expr),+], [$($heading:expr),+]) => {
        #[test]
        fn $name() {
            let output = help(&["tsk", $($arg),+]);
            assert_eq!(output.code, 0);
            assert!(output.stderr.is_empty());
            assert_sections_in_order(&output.stdout, &[$($heading),+]);
        }
    };
}

verb_help_test!(
    add_help_has_reference_sections,
    ["add", "--help"],
    [
        "usage:",
        "Scope",
        "Options",
        "Output",
        "Examples:",
        "Refusals (exit 1):",
        "Exit:"
    ]
);
verb_help_test!(
    watch_help_has_reference_sections,
    ["watch", "--help"],
    [
        "usage:",
        "Arguments",
        "Tasks",
        "Options",
        "Output",
        "Examples:",
        "Refusals (exit 1):",
        "Exit:"
    ]
);
verb_help_test!(
    list_help_has_reference_sections,
    ["list", "--help"],
    [
        "usage:",
        "Arguments",
        "Scope",
        "Filters",
        "Arrange",
        "Options",
        "Output",
        "Examples:",
        "Exit:"
    ]
);
verb_help_test!(
    status_help_has_reference_sections,
    ["status", "--help"],
    [
        "usage:",
        "Arguments",
        "Started",
        "Done",
        "Blocked",
        "Review",
        "Options",
        "Examples:",
        "Refusals (exit 1):",
        "Exit:"
    ]
);
verb_help_test!(
    edit_help_has_reference_sections,
    ["edit", "--help"],
    [
        "usage:",
        "Arguments",
        "Options",
        "Examples:",
        "Refusals (exit 1):",
        "Exit:"
    ]
);
verb_help_test!(
    steps_help_has_reference_sections,
    ["steps", "--help"],
    [
        "usage:",
        "Arguments",
        "Actions",
        "Place",
        "Options",
        "Examples:",
        "Refusals (exit 1):",
        "Exit:"
    ]
);
verb_help_test!(
    artifacts_help_has_reference_sections,
    ["artifacts", "--help"],
    [
        "usage:",
        "Arguments",
        "Actions",
        "Options",
        "Output",
        "Examples:",
        "Refusals (exit 1):",
        "Exit:"
    ]
);
verb_help_test!(
    checks_help_has_reference_sections,
    ["checks", "--help"],
    [
        "usage:",
        "Arguments",
        "Actions",
        "Options",
        "Examples:",
        "Refusals (exit 1):",
        "Exit:"
    ]
);
verb_help_test!(
    reply_help_has_reference_sections,
    ["reply", "--help"],
    [
        "usage:",
        "Arguments",
        "Options",
        "Examples:",
        "Refusals (exit 1):",
        "Exit:"
    ]
);
verb_help_test!(
    dispatch_help_has_reference_sections,
    ["dispatch", "--help"],
    [
        "usage:",
        "Arguments",
        "Options",
        "Examples:",
        "Refusals (exit 1):",
        "Exit:"
    ]
);
verb_help_test!(
    clean_help_has_reference_sections,
    ["clean", "--help"],
    [
        "usage:",
        "Arguments",
        "Options",
        "Output",
        "Examples:",
        "Refusals (exit 1):",
        "Exit:"
    ]
);
verb_help_test!(
    trash_help_has_reference_sections,
    ["trash", "--help"],
    [
        "usage:",
        "Arguments",
        "Actions",
        "Options",
        "Examples:",
        "Refusals (exit 1):",
        "Exit:"
    ]
);
verb_help_test!(
    backup_help_has_reference_sections,
    ["backup", "--help"],
    [
        "usage:",
        "Arguments",
        "Actions",
        "Options",
        "Examples:",
        "Refusals (exit 1):",
        "Exit:"
    ]
);
verb_help_test!(
    restore_help_has_reference_sections,
    ["restore", "--help"],
    [
        "usage:",
        "Arguments",
        "Options",
        "Examples:",
        "Refusals (exit 1):",
        "Exit:"
    ]
);
verb_help_test!(
    archive_help_has_reference_sections,
    ["archive", "--help"],
    [
        "usage:",
        "Arguments",
        "Options",
        "Examples:",
        "Refusals (exit 1):",
        "Exit:"
    ]
);
verb_help_test!(
    unarchive_help_has_reference_sections,
    ["unarchive", "--help"],
    [
        "usage:",
        "Arguments",
        "Options",
        "Examples:",
        "Refusals (exit 1):",
        "Exit:"
    ]
);
verb_help_test!(
    project_help_has_reference_sections,
    ["project", "--help"],
    [
        "usage:",
        "Arguments",
        "Actions",
        "Options",
        "Examples:",
        "Refusals (exit 1):",
        "Exit:"
    ]
);
verb_help_test!(
    env_help_has_reference_sections,
    ["env", "--help"],
    [
        "usage:",
        "Arguments",
        "Actions",
        "Options",
        "Output",
        "Examples:",
        "Refusals (exit 1):",
        "Exit:"
    ]
);
verb_help_test!(
    setup_help_has_reference_sections,
    ["setup", "--help"],
    [
        "usage:",
        "Actions",
        "Options",
        "Output",
        "Examples:",
        "Refusals (exit 1):",
        "Exit:"
    ]
);
verb_help_test!(
    update_help_has_reference_sections,
    ["update", "--help"],
    ["usage:", "Examples:", "Refusals (exit 1):", "Exit:"]
);
verb_help_test!(
    guide_help_has_reference_sections,
    ["guide", "--help"],
    ["usage:", "Examples:", "Exit:"]
);

#[test]
fn help_without_an_operand_is_top_level_help() {
    let via_help = executable(&["help"]);
    let global = executable(&["--help"]);
    assert_eq!(via_help.status.code(), Some(0));
    assert!(via_help.stderr.is_empty());
    assert_eq!(via_help.stdout, global.stdout);
    assert_eq!(
        String::from_utf8(via_help.stdout).expect("UTF-8 help"),
        tsk_tui::cli::presenter::top_level_help()
    );
}

#[test]
fn archive_help_uses_verb_specific_exit_lines() {
    let archive = help(&["tsk", "archive", "--help"]);
    assert!(archive.stdout.contains("0 task archived, or already was"));
    assert!(!archive.stdout.contains("task unarchived"));

    let unarchive = help(&["tsk", "unarchive", "--help"]);
    assert!(unarchive
        .stdout
        .contains("0 task unarchived, or already was"));
    assert!(!unarchive.stdout.contains("archived flag set"));
}

#[test]
fn command_help_lines_have_no_trailing_whitespace() {
    for args in [
        &["--help"][..],
        &["add", "--help"],
        &["list", "--help"],
        &["watch", "--help"],
        &["status", "--help"],
        &["edit", "--help"],
        &["steps", "--help"],
        &["checks", "--help"],
        &["artifacts", "--help"],
        &["reply", "--help"],
        &["dispatch", "--help"],
        &["clean", "--help"],
        &["archive", "--help"],
        &["unarchive", "--help"],
        &["project", "--help"],
        &["env", "--help"],
        &["trash", "--help"],
        &["backup", "--help"],
        &["restore", "--help"],
        &["setup", "--help"],
        &["update", "--help"],
        &["guide", "--help"],
        &["capture", "--help"],
    ] {
        let output = executable(args);
        assert_eq!(output.status.code(), Some(0), "{args:?}");
        let stdout = String::from_utf8(output.stdout).expect("UTF-8 help");
        assert!(
            stdout.lines().all(|line| line == line.trim_end()),
            "{args:?} contains trailing whitespace:\n{stdout}"
        );
    }
}

/// Help is reference text at 80 columns, and an example copies as one command: a wrapped
/// example would paste as two broken lines.
#[test]
fn help_fits_80_columns_and_examples_never_wrap() {
    for command in [
        "",
        "add",
        "list",
        "watch",
        "status",
        "edit",
        "steps",
        "checks",
        "artifacts",
        "reply",
        "dispatch",
        "clean",
        "archive",
        "unarchive",
        "project",
        "env",
        "trash",
        "backup",
        "restore",
        "setup",
        "update",
        "guide",
        "capture",
    ] {
        let args: Vec<&str> = ["tsk", "help", command]
            .into_iter()
            .filter(|arg| !arg.is_empty())
            .collect();
        let output = help(&args);
        assert_eq!(output.code, 0, "{args:?}");
        for line in output.stdout.lines() {
            assert!(
                line.chars().count() <= 80,
                "{args:?} help is wider than 80 columns: {line:?}"
            );
        }
        let examples = output
            .stdout
            .lines()
            .skip_while(|line| *line != "Examples:")
            .skip(1)
            .take_while(|line| !line.is_empty());
        for line in examples {
            assert!(
                ["  tsk ", "  cat ", "  echo "]
                    .iter()
                    .any(|command| line.starts_with(command)),
                "{args:?} example wraps mid-command: {line:?}"
            );
        }
    }
}

#[test]
fn every_command_help_purpose_is_a_capitalized_sentence() {
    for args in [
        &["add", "--help"][..],
        &["list", "--help"],
        &["watch", "--help"],
        &["status", "--help"],
        &["edit", "--help"],
        &["steps", "--help"],
        &["checks", "--help"],
        &["artifacts", "--help"],
        &["reply", "--help"],
        &["dispatch", "--help"],
        &["clean", "--help"],
        &["archive", "--help"],
        &["unarchive", "--help"],
        &["project", "--help"],
        &["env", "--help"],
        &["trash", "--help"],
        &["backup", "--help"],
        &["restore", "--help"],
        &["setup", "--help"],
        &["update", "--help"],
        &["guide", "--help"],
        &["capture", "--help"],
    ] {
        let output = help(&["tsk", args[0], "--help"]);
        let purpose = output
            .stdout
            .split("\n\n")
            .nth(1)
            .expect("purpose after usage");
        assert!(
            purpose.chars().next().is_some_and(char::is_uppercase) && purpose.ends_with('.'),
            "{args:?} purpose should be a capitalized sentence: {purpose:?}"
        );
    }
}

#[test]
fn help_operand_matches_verb_help_byte_for_byte() {
    let via_help = executable(&["help", "add"]);
    let direct = executable(&["add", "--help"]);
    assert_eq!(via_help.status.code(), Some(0));
    assert!(via_help.stderr.is_empty());
    assert_eq!(via_help.stdout, direct.stdout);
}

#[test]
fn capture_help_prints_without_opening_the_popup() {
    let via_help = executable(&["help", "capture"]);
    let direct = executable(&["capture", "--help"]);
    assert_eq!(via_help.status.code(), Some(0));
    assert!(via_help.stderr.is_empty());
    assert!(String::from_utf8_lossy(&via_help.stdout)
        .starts_with("usage: tsk capture [--state-dir <dir>]"));
    assert_eq!(via_help.stdout, direct.stdout);
    assert_eq!(direct.status.code(), Some(0));
}

#[test]
fn capture_refuses_another_argument_and_says_why() {
    let output = executable(&["capture", "--bogus"]);
    assert_eq!(output.status.code(), Some(2));
    assert_eq!(
        String::from_utf8_lossy(&output.stderr),
        "tsk capture: unknown argument --bogus\nusage: tsk capture [--state-dir <dir>]\n"
    );
}

#[test]
fn unknown_help_operand_is_a_usage_error() {
    let output = executable(&["help", "nope"]);
    assert_eq!(output.status.code(), Some(2));
    assert!(output.stdout.is_empty());
    assert_eq!(
        String::from_utf8(output.stderr).expect("UTF-8 usage error"),
        "tsk help: unknown command nope\nusage: tsk help [<command>]\n"
    );
}

#[test]
fn add_version_is_not_a_global_flag_after_the_verb() {
    let output = help(&["tsk", "add", "--version"]);
    assert_eq!(output.code, 2);
    assert!(output.stdout.is_empty());
    assert!(output.stderr.starts_with("tsk add:"));
}

#[test]
fn version_flags_print_the_package_version() {
    for flag in ["--version", "-V"] {
        let output = Command::new(env!("CARGO_BIN_EXE_tsk"))
            .arg(flag)
            .output()
            .expect("run version flag");
        assert_eq!(output.status.code(), Some(0));
        assert!(output.stderr.is_empty());
        assert_eq!(
            String::from_utf8(output.stdout).expect("UTF-8 version"),
            format!("tsk {}\n", env!("CARGO_PKG_VERSION"))
        );
    }
}

#[test]
fn dash_h_is_help_for_tsk_and_every_command() {
    // The binary routes `tsk -h`, `capture -h` and `update -h` before the headless runner.
    for args in [
        &["-h"][..],
        &["capture", "-h"],
        &["update", "-h"],
        &["guide", "-h"],
        &["setup", "-h"],
        &["help", "-h"],
    ] {
        let short = executable(args);
        let mut long_args: Vec<&str> = args.to_vec();
        for arg in &mut long_args {
            if *arg == "-h" {
                *arg = "--help";
            }
        }
        let long = executable(&long_args);
        assert_eq!(short.status.code(), Some(0), "{args:?}: {short:?}");
        assert_eq!(short.stdout, long.stdout, "{args:?}");
        assert!(!short.stdout.is_empty(), "{args:?}");
    }
    for verb in [
        "add",
        "list",
        "watch",
        "status",
        "edit",
        "steps",
        "checks",
        "artifacts",
        "reply",
        "dispatch",
        "clean",
        "trash",
        "backup",
        "restore",
        "archive",
        "unarchive",
        "project",
    ] {
        let short = help(&["tsk", verb, "-h"]);
        let long = help(&["tsk", verb, "--help"]);
        assert_eq!(short.code, 0, "{verb}: {short:?}");
        assert_eq!(short, long, "{verb}");
    }
}

#[test]
fn dash_h_after_a_double_dash_stays_text() {
    let output = help(&[
        "tsk",
        "reply",
        "T1",
        "--",
        "-h",
        "--state-dir",
        "/nonexistent",
    ]);
    assert_ne!(output.code, 0);
    assert!(!output.stdout.starts_with("usage:"), "{output:?}");
}

#[test]
fn unknown_flags_print_a_one_line_hint_before_the_usage() {
    for (args, hint) in [
        (
            &["tsk", "add", "-t", "x", "--description", "y"][..],
            "hint: use -n or --notes for the notes",
        ),
        (
            &["tsk", "edit", "T1", "--description", "y"],
            "hint: use --notes for the notes, or --append-notes to add to them",
        ),
        (
            &["tsk", "edit", "T1", "--state", "done"],
            "hint: set a status with tsk status <task> <status>",
        ),
        (
            &["tsk", "reply", "T1", "-m", "yes"],
            "hint: the reply text is an argument: tsk reply <task> <text>",
        ),
        (
            &["tsk", "status", "T1", "blocked", "--message", "why"],
            "hint: say why with --why (blocked), or what was done with --done (review)",
        ),
        (
            &["tsk", "add", "-t", "x", "--name", "y"],
            "hint: use -t or --title for the title",
        ),
        (
            &["tsk", "list", "--stauts", "open"],
            "hint: did you mean --status?",
        ),
        (
            &["tsk", "edit", "T1", "--titel=x"],
            "hint: did you mean --title?",
        ),
        (
            &["tsk", "status", "T1", "done", "--cleen"],
            "hint: did you mean --clean?",
        ),
    ] {
        let output = help(args);
        assert_eq!(output.code, 2, "{args:?}");
        let lines: Vec<&str> = output.stderr.lines().collect();
        assert!(lines[0].contains("unknown"), "{args:?}: {}", output.stderr);
        assert_eq!(lines[1], hint, "{args:?}");
        assert!(lines[2].starts_with("usage: "), "{args:?}");
    }
    // A flag far from every known one gets no guess.
    let output = help(&["tsk", "edit", "T1", "--zzzzzzzz"]);
    assert!(!output.stderr.contains("hint:"), "{}", output.stderr);
}
