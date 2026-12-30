//! Help screens for board, backup, setup, update, capture, and guide commands.

use super::help::{
    exit_line, group, help, home_refusals, lines, HelpDoc, BACKUP_USAGE, CAPTURE_USAGE,
    GUIDE_USAGE, HOME_OPTION, PROJECT_USAGE, RESTORE_USAGE, TRASH_USAGE,
};
use crate::cli::CliOutput;

pub fn trash_help() -> CliOutput {
    help(HelpDoc {
        usage: lines(TRASH_USAGE),
        purpose: "Restore a deleted task to the board.".into(),
        groups: vec![
            group(
                "Arguments",
                &[(
                    "<task>",
                    "a task number or UUID of a task in trash; tsk list --deleted shows it",
                )],
            ),
            group(
                "Actions",
                &[("restore", "put the task back, with its number")],
            ),
            group(
                "Options",
                &[("--state-dir <dir>", "use another board store")],
            ),
        ],
        examples: vec![
            "tsk list --deleted --all".into(),
            "tsk trash restore T12".into(),
        ],
        refusals: vec!["<task> is not in trash".into()],
        exit: exit_line("task restored", Some("the task is not in trash"), true),
    })
}

pub fn backup_help() -> CliOutput {
    help(HelpDoc {
        usage: lines(BACKUP_USAGE),
        purpose: "Back the task store and config.toml up to git repositories.".into(),
        groups: vec![
            group(
                "Arguments",
                &[
                    ("<git-url>", "a git URL, or a local repository path"),
                    ("<target>", "a target's number in list, its URL, or its path"),
                ],
            ),
            group(
                "Actions",
                &[
                    (
                        "setup",
                        "create or reuse a private GitHub repository with gh, then add it",
                    ),
                    ("now", "back up to every target now (the default)"),
                    (
                        "add",
                        "add a target to config.toml and test it with a first backup",
                    ),
                    ("list", "show each target, its last backup, and its last error"),
                    ("remove", "remove a target; backups already pushed stay"),
                ],
            ),
            group(
                "Options",
                &[
                    (
                        "--repo <name>",
                        "with setup: name, owner/name, or host/owner/name (default tsk-backup)",
                    ),
                    (
                        "--every <when>",
                        "with add: save (the default) or daily",
                    ),
                    ("--state-dir <dir>", "use another board store"),
                ],
            ),
        ],
        examples: vec![
            "tsk backup setup".into(),
            "tsk backup add git@github.com:me/tsk-backup.git".into(),
            "tsk backup add /srv/tsk.git --every daily".into(),
            "tsk backup list".into(),
            "tsk backup".into(),
        ],
        refusals: vec![
            "no backup targets, or no target matches <target>".into(),
            "setup: gh missing or not logged in, or the repository is public or holds other content".into(),
            "a target failed to back up (a new target stays added)".into(),
        ],
        exit: exit_line(
            "backed up, added, listed, or removed",
            Some("refused, or a target failed"),
            false,
        ),
    })
}

pub fn restore_help() -> CliOutput {
    help(HelpDoc {
        usage: lines(RESTORE_USAGE),
        purpose: "List the backed-up versions of the task store, or replace the store with one."
            .into(),
        groups: vec![
            group(
                "Arguments",
                &[(
                    "<version>",
                    "a version id, even one only --all lists; without one, a terminal asks",
                )],
            ),
            group(
                "Options",
                &[
                    ("--all", "list every version, not the newest 20 per machine"),
                    ("--state-dir <dir>", "use another board store"),
                ],
            ),
        ],
        examples: vec!["tsk restore".into(), "tsk restore 3f9a1c2e".into()],
        refusals: vec![
            "no backup targets, or an unknown version".into(),
            "a board or quick capture is open on the store".into(),
            "the version is newer than this tsk, or is not a store".into(),
        ],
        exit: exit_line(
            "listed, or restored",
            Some("refused, nothing replaced"),
            true,
        ),
    })
}

pub fn archive_help(verb: &str) -> CliOutput {
    let antiverb = if verb == "archive" {
        "unarchive"
    } else {
        "archive"
    };
    let (purpose, success) = if verb == "archive" {
        (
            "Hide a task from the working views. It keeps its status and number.",
            "task archived, or already was",
        )
    } else {
        (
            "Put an archived task back in the working views, in its status.",
            "task unarchived, or already was",
        )
    };
    help(HelpDoc {
        usage: vec![format!(
            "tsk {verb} <task>... [--json] [--compact] [--home <name>] [--state-dir <dir>]"
        )],
        purpose: purpose.into(),
        groups: vec![
            group(
                "Arguments",
                &[(
                    "<task>...",
                    "a task number or UUID; several change as one set",
                )],
            ),
            group(
                "Options",
                &[
                    HOME_OPTION,
                    ("--state-dir <dir>", "use another board store"),
                ],
            ),
            group(
                "Output",
                &[
                    ("--json", "print a JSON receipt of the change"),
                    ("--compact", "with --json: leave out null and empty fields"),
                ],
            ),
        ],
        examples: vec![
            format!("tsk {verb} T12"),
            format!("tsk {verb} T12 T205"),
            format!("tsk {antiverb} T12"),
        ],
        refusals: vec!["unknown-task, soft-deleted-task".into(), home_refusals()],
        exit: exit_line(success, Some("unknown or deleted task"), true),
    })
}

pub fn project_help() -> CliOutput {
    help(HelpDoc {
        usage: lines(PROJECT_USAGE),
        purpose: "Archive, unarchive, or title a whole project, or say which directory here is one. Its tasks keep their statuses."
            .into(),
        groups: vec![
            group(
                "Arguments",
                &[
                    ("<name>", "a project title, basename, or path"),
                    ("<title>", "the name the project shows under, unique"),
                    ("<path>", "a directory of this machine; the repository here when left out"),
                ],
            ),
            group(
                "Actions",
                &[
                    ("archive", "hide the project from the working views"),
                    (
                        "unarchive",
                        "put it back; tasks archived on their own stay archived",
                    ),
                    (
                        "title",
                        "show the project under <title>, or its folder name with --clear",
                    ),
                    ("link", "record that <path> is this project of the board"),
                    ("add", "make a new project of <path>"),
                ],
            ),
            group(
                "Options",
                &[
                    ("--clear", "with title: remove the title"),
                    HOME_OPTION,
                    ("--state-dir <dir>", "use another board store"),
                ],
            ),
        ],
        examples: vec![
            "tsk project archive atlas".into(),
            "tsk project unarchive atlas".into(),
            "tsk project title ~/sites/a/wp-content \"Site A\"".into(),
            "tsk project link atlas ~/code/atlas".into(),
        ],
        refusals: vec![
            "no project named <name> has tasks".into(),
            "project <name> is ambiguous: <paths>".into(),
            "title: unknown-project, title-taken, invalid-title".into(),
            "link: unknown-project, invalid-path, checkout-taken".into(),
            "add: invalid-path, checkout-taken, title-taken, invalid-title".into(), home_refusals()],
        exit: exit_line(
            "project archived, unarchived, titled, linked, or added, or already was",
            Some("no project of that name has tasks, the name is ambiguous, or a value refuses"),
            true,
        ),
    })
}

pub fn setup_help() -> CliOutput {
    help(HelpDoc {
        usage: crate::setup_agent::USAGE
            .lines()
            .map(|line| line.trim_start_matches("usage:").trim().to_string())
            .collect(),
        purpose: "Register tsk with Herdr or Rex, or install the agent skills: tsk-cli works the board, tsk-coordinator runs builder agents. On a terminal, bare tsk setup asks about each skill for every detected agent.".into(),
        groups: vec![
            group(
                "Actions",
                &[
                    ("herdr", "register the plugin and its shortcuts with Herdr"),
                    (
                        "rex",
                        "add the board (alt+t) and quick-capture (alt+a) keys to the Rex config",
                    ),
                    (
                        "agents",
                        "install or update the skills for every detected agent",
                    ),
                    (
                        "<agent>",
                        "install the skills for claude, pi, omp, cursor, grok, codex, or opencode",
                    ),
                    ("--skill-dir <path>", "install the skills under <path>"),
                ],
            ),
            group(
                "Skills",
                &[
                    ("--cli", "tsk-cli only, the default"),
                    ("--coordinator", "tsk-coordinator only"),
                    ("--all", "both skills"),
                    (
                        "--installed",
                        "refresh only the skills already installed, never adding one",
                    ),
                ],
            ),
            group(
                "Options",
                &[
                    (
                        "--check",
                        "with herdr: print bound if both plugin commands are in the Herdr config, else unbound; with rex: bound if the Rex config loads tsk's keys",
                    ),
                    (
                        "--board-key <key>",
                        "with rex: open the board on <key> instead, in Rex notation (ctrl+b>t), or none",
                    ),
                    (
                        "--capture-key <key>",
                        "with rex: open quick capture on <key> instead, or none",
                    ),
                    ("--yes", "with agents: install without asking"),
                    ("--force", "rewrite a skill whose version already matches"),
                ],
            ),
            group(
                "Output",
                &[
                    ("--json", "print a machine-readable report"),
                    (
                        "--detected-ids",
                        "print the detected agent ids, space-separated",
                    ),
                    (
                        "--skill-states",
                        "print embedded <version>, then one line per detected agent: id, state, version, path",
                    ),
                ],
            ),
        ],
        examples: vec![
            "tsk setup herdr".into(),
            "tsk setup rex --board-key ctrl+b>t".into(),
            "tsk setup agents --yes".into(),
            "tsk setup claude --all".into(),
            "tsk setup codex --installed".into(),
        ],
        refusals: vec![
            "skill-exists: the installed skill already has this version".into(),
            "--installed with no tsk skill installed there".into(),
            "a symlinked skills root, skill folder, or skill file".into(),
            "Herdr setup failed".into(),
            "Rex setup failed, or a key is taken and the terminal cannot ask".into(),
        ],
        exit: exit_line("setup done, or guidance printed", Some("refused or failed"), false),
    })
}

pub fn update_help() -> CliOutput {
    help(HelpDoc {
        usage: vec!["tsk update".into()],
        purpose: "Install the latest stable release over an installer-managed copy. A Homebrew copy prints the brew command instead.".into(),
        groups: Vec::new(),
        examples: vec!["tsk update".into()],
        refusals: vec!["the update could not be installed".into()],
        exit: exit_line(
            "latest stable release installed or staged, or Homebrew guidance printed",
            Some("update failed"),
            false,
        ),
    })
}

pub fn capture_help() -> CliOutput {
    help(HelpDoc {
        usage: lines(CAPTURE_USAGE),
        purpose: "Open quick capture in this terminal. A save or a discard exits. With several Homes it goes to the one that has this directory, or asks which.".into(),
        groups: vec![group(
            "Options",
            &[HOME_OPTION, ("--state-dir <dir>", "use another board store")],
        )],
        examples: vec!["tsk capture".into(), "tsk capture --home work".into()],
        refusals: Vec::new(),
        exit: exit_line(
            "saved or discarded",
            Some("the terminal could not open it"),
            false,
        ),
    })
}

pub fn guide_help() -> CliOutput {
    help(HelpDoc {
        usage: lines(GUIDE_USAGE),
        purpose: "Print the agent workflow: the skill tsk setup installs.".into(),
        groups: vec![group(
            "Arguments",
            &[
                (
                    "worker",
                    "only the workflow and exit codes, for an agent on one task",
                ),
                ("refine", "only how to refine a task"),
                ("dispatch", "only dispatch and cleanup, with exit codes"),
            ],
        )],
        examples: vec!["tsk guide".into(), "tsk guide worker".into()],
        refusals: Vec::new(),
        exit: exit_line("agent workflow printed", None, false),
    })
}
