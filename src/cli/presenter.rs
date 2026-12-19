//! Text output for headless command results.

use std::collections::BTreeMap;

use super::CliOutput;
use crate::cli::add::{AddError, FlagAddResult};
use crate::cli::archive::{
    ArchiveCliError, ArchiveResult, ProjectResult, ProjectTitleError, ProjectTitleResult,
};
use crate::cli::checks::{ChecksError, ChecksResult};
use crate::cli::edit::{EditError, EditResult};
use crate::cli::list::{ListError, ListFormat, ListOutput, ListResult, ListRow, ListView};
use crate::cli::parser::TaskAddress;
use crate::cli::status::{StatusError, StatusResult};
use crate::cli::steps::{StepLine, StepsError, StepsResult};
use crate::cli::trash::{TrashCliError, TrashRestoreResult};
use crate::dispatch::{
    BranchCleanup, CleanupError, CleanupResult, DispatchError, DispatchResult, PromptPreview,
    WorkspaceCleanup, WorktreeCleanup,
};
use crate::domain::HumanStatus;
use crate::ui::queue::{GroupBy, SortBy};
use crate::ui::terminal_text;

fn human_reason(reason: &str) -> String {
    terminal_text(reason)
}

/// One command's `--help`. Every command uses one set of group headings, in this order:
/// `Arguments` (positional values), `Actions` (subcommands), flag groups named for what they
/// select or the status they go with (`Scope`, `Filters`, `Arrange`, `Place`, `Started`,
/// `Done`, `Blocked`, `Review`), `Options` (every other flag), then `Output`. Examples fit on
/// one 80-column line, so none wraps mid-command.
struct HelpDoc {
    usage: Vec<String>,
    purpose: String,
    groups: Vec<HelpGroup>,
    examples: Vec<String>,
    refusals: Vec<String>,
    exit: String,
}

struct HelpGroup {
    heading: String,
    options: Vec<(String, String)>,
}

impl HelpDoc {
    fn render(self) -> String {
        const WIDTH: usize = 80;
        let mut output = String::new();
        // A wrapped form hangs deeper than the next form starts, so each form reads as one.
        for (index, usage) in self.usage.iter().enumerate() {
            let prefix = if index == 0 { "usage: " } else { "       " };
            append_usage_wrapped(&mut output, prefix, "           ", usage, WIDTH);
        }
        output.push('\n');
        append_help_wrapped(&mut output, "", "", &self.purpose, WIDTH);
        output.push('\n');

        for group in self.groups.iter().filter(|group| !group.options.is_empty()) {
            output.push_str(&group.heading);
            output.push('\n');
            let width = group
                .options
                .iter()
                .map(|(flag, _)| flag.len())
                .max()
                .unwrap_or(0);
            for (flag, text) in &group.options {
                let prefix = format!("  {flag:width$}  ");
                let continuation = " ".repeat(prefix.len());
                append_help_wrapped(&mut output, &prefix, &continuation, text, WIDTH);
            }
            output.push('\n');
        }

        if !self.examples.is_empty() {
            output.push_str("Examples:\n");
            for example in &self.examples {
                append_help_wrapped(&mut output, "  ", "  ", example, WIDTH);
            }
        }
        if !self.refusals.is_empty() {
            output.push_str("\nRefusals (exit 1):\n");
            for refusal in &self.refusals {
                append_help_wrapped(&mut output, "  ", "    ", refusal, WIDTH);
            }
        }
        if !self.exit.is_empty() {
            output.push_str("\nExit:\n");
            append_help_wrapped(&mut output, "  ", "  ", &self.exit, WIDTH);
        }
        output
    }
}

fn help(doc: HelpDoc) -> CliOutput {
    CliOutput {
        stdout: doc.render(),
        stderr: String::new(),
        code: 0,
    }
}

fn group(heading: &str, options: &[(&str, &str)]) -> HelpGroup {
    HelpGroup {
        heading: heading.into(),
        options: options
            .iter()
            .map(|(flag, text)| ((*flag).into(), (*text).into()))
            .collect(),
    }
}

/// Usage lines shared by a command's `--help` and its usage errors, so the two never disagree.
const ADD_USAGE: &[&str] = &[
    "tsk add -t <title> [-n <notes>] [-p <project> | --desk] [--thread <name>] [--assignee <name> | --unassign] [--base <branch> | --clear-base] [--due <date>] [--step <text>]... [--after <task>]... [--status open|ready] [--json] [--compact] [--state-dir <dir>]",
    "tsk add [--file <path|->] [--state-dir <dir>]",
];
const LIST_USAGE: &[&str] = &[
    "tsk list [-p <project> | --desk | --all] [--thread <name> | --no-thread] [--assignee <name>] [--open | --ready | --on-deck | --done | --deleted | --archived] [--status <list>] [--needs-you | --in-motion] [--on <who>] [-q <words>] [--since <when>] [--group <by>] [--sort <by>] [--limit <n>] [--offset <n>] [--json] [--compact] [--fields <keys>] [--format tsv] [--count | --summary] [--state-dir <dir>]",
    "tsk list <task>... [--json] [--compact] [--include <parts>] [--fields <keys>] [--format tsv] [--state-dir <dir>]",
];
const STATUS_USAGE: &[&str] = &[
    "tsk status <task>... <status> [--json] [--compact] [--state-dir <dir>]",
    "tsk status <task>... started [--no-dispatch | --again] [--force]",
    "tsk status <task> started --reply <text> [--send]",
    "tsk status <task> done [--clean | --merge]",
    "tsk status <task> blocked [--why <text>] [--needs <text>] [--option <text>]... [--on <who>]",
    "tsk status <task> review [--done <text>] [--check <text>]... [--next <text>] [--on <who>]",
];
const EDIT_USAGE: &[&str] = &[
    "tsk edit <task>... [--title <title>] [--notes <notes> | --append-notes <text>] [--assignee <name> | --unassign] [--thread <name> | --clear-thread] [--base <branch> | --clear-base] [--due <date> | --clear-due] [--after <task>]... [--clear-after] [--on <who>] [--json] [--compact] [--state-dir <dir>]",
];
const STEPS_USAGE: &[&str] = &[
    "tsk steps <task> add <text> [<place>] [--json] [--compact] [--state-dir <dir>]",
    "tsk steps <task> toggle <step-short-id> [--json] [--compact] [--state-dir <dir>]",
    "tsk steps <task> check|uncheck <step-short-id>... [--json] [--compact] [--state-dir <dir>]",
    "tsk steps <task> rename <step-short-id> <text> [--json] [--compact] [--state-dir <dir>]",
    "tsk steps <task> move <step-short-id> <place> [--json] [--compact] [--state-dir <dir>]",
    "tsk steps <task> remove <step-short-id> [--json] [--compact] [--state-dir <dir>]",
];
const CHECKS_USAGE: &[&str] = &[
    "tsk checks <task> set <n> open|passed|failed [--json] [--compact] [--state-dir <dir>]",
    "tsk checks <task> set <n>=<state>... [--json] [--compact] [--state-dir <dir>]",
];
const REPLY_USAGE: &[&str] =
    &["tsk reply <task> <text> [--send] [--json] [--compact] [--state-dir <dir>]"];
const DISPATCH_USAGE: &[&str] = &[
    "tsk dispatch <task> [--again] [--base <branch>] [--json] [--compact] [--state-dir <dir>]",
    "tsk dispatch <task> --show-prompt [--base <branch>] [--state-dir <dir>]",
];
const CLEAN_USAGE: &[&str] =
    &["tsk clean <task> [--merge] [--json] [--compact] [--state-dir <dir>]"];
const PROJECT_USAGE: &[&str] = &[
    "tsk project archive <name> [--state-dir <dir>]",
    "tsk project unarchive <name> [--state-dir <dir>]",
    "tsk project title <name> <title> [--state-dir <dir>]",
    "tsk project title <name> --clear [--state-dir <dir>]",
];
const TRASH_USAGE: &[&str] = &["tsk trash restore <task> [--state-dir <dir>]"];
const WATCH_USAGE: &[&str] = &[
    "tsk watch --once [-p <project> | --desk | --all] [--thread <name> | --no-thread] [--assignee <name>] [--open | --ready | --done | --archived] [--status <list>] [--needs-you | --in-motion] [--on <who>] [-q <words>] [--immediate] [--timeout <secs>] [--interval-ms <ms>] [--json] [--compact] [--fields <keys>] [--state-dir <dir>]",
    "tsk watch --once <task>... [--status <list>] [--needs-you | --in-motion] [--on <who>] [-q <words>] [--immediate] [--timeout <secs>] [--interval-ms <ms>] [--json] [--compact] [--fields <keys>] [--state-dir <dir>]",
];
const BACKUP_USAGE: &[&str] = &[
    "tsk backup setup [--repo <name>] [--state-dir <dir>]",
    "tsk backup [now] [--state-dir <dir>]",
    "tsk backup add <git-url> [--every <when>] [--state-dir <dir>]",
    "tsk backup list [--state-dir <dir>]",
    "tsk backup remove <target> [--state-dir <dir>]",
];
const RESTORE_USAGE: &[&str] = &["tsk restore [<version>] [--all] [--state-dir <dir>]"];
const CAPTURE_USAGE: &[&str] = &["tsk capture [--state-dir <dir>]"];

fn lines(usage: &[&str]) -> Vec<String> {
    usage.iter().map(|line| (*line).to_string()).collect()
}

/// `usage: <first>` then each further form indented under it.
fn usage_block(usage: &[impl AsRef<str>]) -> String {
    usage
        .iter()
        .enumerate()
        .map(|(index, line)| {
            let prefix = if index == 0 { "usage: " } else { "       " };
            format!("{prefix}{}\n", line.as_ref())
        })
        .collect()
}

/// A usage error: the reason, a `hint:` line for a mistyped flag, then every usage form of
/// the command (exit 2).
fn usage_error(verb: &str, reason: &str, usage: &[&str]) -> CliOutput {
    let hint = unknown_flag(reason)
        .and_then(|flag| flag_hint(verb, flag, usage))
        .map(|hint| format!("hint: {}\n", terminal_text(&hint)))
        .unwrap_or_default();
    CliOutput {
        stdout: String::new(),
        stderr: format!(
            "tsk {verb}: {}\n{hint}{}",
            human_reason(reason),
            usage_block(usage)
        ),
        code: 2,
    }
}

/// The flag an `unknown <verb> argument <flag>` refusal names, without any `=<value>`.
fn unknown_flag(reason: &str) -> Option<&str> {
    let (_, rest) = reason.split_once("argument ")?;
    if !reason.starts_with("unknown ") || !rest.starts_with('-') {
        return None;
    }
    Some(rest.split_once('=').map_or(rest, |(flag, _)| flag))
}

/// A one-line correction for a flag the command does not take: the usual mistakes first,
/// then the nearest flag the command's usage names, within two edits.
pub(crate) fn flag_hint(verb: &str, flag: &str, usage: &[&str]) -> Option<String> {
    let known: Vec<&str> = usage
        .iter()
        .flat_map(|line| line.split_whitespace())
        .map(|token| token.trim_matches(|c: char| matches!(c, '[' | ']' | '|' | '.' | ',')))
        .filter(|token| token.starts_with('-') && token.len() > 1)
        .collect();
    let has = |name: &str| known.contains(&name);
    let notes = || {
        if has("-n") {
            "use -n or --notes for the notes"
        } else {
            "use --notes for the notes, or --append-notes to add to them"
        }
    };
    let fixed = match flag {
        "--description" | "--desc" | "--body" | "--note" | "--details" | "--detail"
            if has("--notes") || has("-n") =>
        {
            Some(notes().to_string())
        }
        "--state" | "--status" | "--set-status" | "-s" if verb != "list" => {
            Some("set a status with tsk status <task> <status>".into())
        }
        "--name" | "--summary" if has("--title") || has("-t") => {
            Some("use -t or --title for the title".into())
        }
        "-m" | "--message" | "--msg" | "--comment" | "--text" => match verb {
            "reply" => Some("the reply text is an argument: tsk reply <task> <text>".into()),
            "status" => {
                Some("say why with --why (blocked), or what was done with --done (review)".into())
            }
            "steps" => Some("the step text is an argument: tsk steps <task> add <text>".into()),
            "add" | "edit" => Some(notes().to_string()),
            _ => None,
        },
        _ => None,
    };
    fixed.or_else(|| {
        known
            .iter()
            .filter(|name| name.starts_with("--"))
            .map(|name| (edit_distance(flag, name), *name))
            .filter(|(distance, _)| *distance <= 2)
            .min()
            .map(|(_, name)| format!("did you mean {name}?"))
    })
}

/// Levenshtein distance over characters.
fn edit_distance(left: &str, right: &str) -> usize {
    let right: Vec<char> = right.chars().collect();
    let mut row: Vec<usize> = (0..=right.len()).collect();
    for (i, a) in left.chars().enumerate() {
        let mut previous = row[0];
        row[0] = i + 1;
        for (j, b) in right.iter().enumerate() {
            let substitute = previous + usize::from(a != *b);
            previous = row[j + 1];
            row[j + 1] = substitute.min(row[j] + 1).min(previous + 1);
        }
    }
    row[right.len()]
}

fn exit_line(success: &str, refusal: Option<&str>, store_io: bool) -> String {
    let mut clauses = vec![format!("0 {success}")];
    if let Some(refusal) = refusal {
        clauses.push(format!("1 {refusal}"));
    }
    clauses.push("2 usage, nothing persisted".into());
    if store_io {
        clauses.push("3 store I/O, verify with list".into());
    }
    clauses.join(" · ")
}

pub fn top_level_help() -> String {
    concat!(
        "usage: tsk [capture] | <command> [args] | help [<command>] | --help | --version\n\n",
        "Tasks\n",
        "  add      create a task, or every task in a JSON plan\n",
        "  list     read tasks\n",
        "  watch    wait until matching tasks change\n",
        "  status   set a task's status, block it, or put it up for review\n",
        "  edit     change title, notes, assignee, base, due, after, or who it waits on\n",
        "  steps    add, toggle, rename, move, or remove a step\n",
        "  checks   mark a review check open, passed, or failed\n",
        "  reply    answer a block, or give feedback on a review\n",
        "  dispatch launch a task's assigned agent in its own worktree\n",
        "  clean    remove a dispatched task's worktree and merged branch\n\n",
        "Board\n",
        "  archive    hide a task from the working views\n",
        "  unarchive  put an archived task back\n",
        "  project    archive or unarchive a project\n",
        "  trash      restore a deleted task\n",
        "  backup     back the store up to one or more git repositories\n",
        "  restore    put a backed-up version of the store back\n\n",
        "Setup\n",
        "  setup    register with Herdr or Rex, or install the agent skill\n",
        "  update   install the latest stable release\n",
        "  guide    print the agent workflow\n\n",
        "Statuses\n",
        "  open     captured, not yet picked (inbox)\n",
        "  ready    picked, up next (on deck)\n",
        "  started  in motion\n",
        "  blocked  waiting on something\n",
        "  review   done by the agent, waiting on you\n",
        "  done     closed\n\n",
        "Run `tsk help <command>` or `tsk <command> --help` for one command.\n",
        "Agents: run `tsk guide`, or read https://gettsk.sh/docs/agents.md\n"
    )
    .into()
}

pub fn help_usage(reason: &str) -> CliOutput {
    CliOutput {
        stdout: String::new(),
        stderr: format!(
            "tsk help: {}\nusage: tsk help [<command>]\n",
            human_reason(reason)
        ),
        code: 2,
    }
}

pub fn add_help() -> CliOutput {
    help(HelpDoc {
        usage: lines(ADD_USAGE),
        purpose: "Create one task, or every task in a JSON plan.".into(),
        groups: vec![
            group(
                "Scope",
                &[
                    (
                        "-p, --project <project>",
                        "a project on the board, or an absolute path",
                    ),
                    ("--desk", "the desk"),
                ],
            ),
            group(
                "Options",
                &[
                    ("-t, --title <title>", "the title (required without a plan)"),
                    ("-n, --notes <notes>", "notes"),
                    ("--thread <name>", "a thread label"),
                    (
                        "--assignee <name>",
                        "an agent profile from config.toml, me, or a person's name",
                    ),
                    ("--unassign", "create without an assignee"),
                    (
                        "--base <branch>",
                        "dispatch from this existing branch of the project",
                    ),
                    ("--clear-base", "dispatch from the project's default branch"),
                    (
                        "--due <date>",
                        "the day it is due, as YYYY-MM-DD; no time of day",
                    ),
                    ("--step <text>", "a step, in order; repeat for more"),
                    (
                        "--after <task>",
                        "run after this task; repeat for more",
                    ),
                    ("--status open|ready", "the status it starts in (open)"),
                    (
                        "--file <path|->",
                        "read a JSON plan from a file, or - for stdin",
                    ),
                    ("--state-dir <dir>", "use another board store"),
                    ("--flag=<value>", "use = for a value that starts with -"),
                ],
            ),
            group(
                "Output",
                &[
                    ("--json", "print the result as JSON (a plan always does)"),
                    ("--compact", "with --json: leave out null and empty fields"),
                ],
            ),
        ],
        examples: vec![
            "tsk add -t \"Draft release notes\"".into(),
            "tsk add -t \"Buy milk\" --desk".into(),
            "tsk add -t \"Fix login timeout\" -p atlas --thread auth".into(),
            "tsk add -t \"Ship it\" --step tests --after T12 --status ready".into(),
            "tsk add --file plan.json".into(),
            "cat plan.json | tsk add".into(),
        ],
        refusals: vec![
            "empty-title, invalid-title, unknown-project, project-archived, unknown-base, invalid-due, invalid-after, empty-step-text, invalid-step-text".into(),
            "in a plan item: invalid-item, invalid-ref, invalid-thread, invalid-assignee, invalid-after, invalid-due, empty-step-text, invalid-step-text".into(),
        ],
        exit: exit_line(
            "every item created or already there",
            Some("an item refused; retry only the failed items"),
            true,
        ),
    })
}

pub fn list_help(_terminal_width: Option<usize>) -> CliOutput {
    help(HelpDoc {
        usage: lines(LIST_USAGE),
        purpose: "Read the tasks in a scope, or tasks in full.".into(),
        groups: vec![
            group(
                "Arguments",
                &[(
                    "<task>...",
                    "task numbers or UUIDs: each task in full, in the order given; takes no scope, filter, or arrange flag",
                )],
            ),
            group(
                "Scope",
                &[
                    ("-p, --project <project>", "a project"),
                    ("--desk", "the desk"),
                    ("--all", "every project and the desk"),
                ],
            ),
            group(
                "Filters",
                &[
                    ("--thread <name>", "only tasks on this thread"),
                    ("--no-thread", "only tasks without a thread"),
                    (
                        "--assignee <name>",
                        "only tasks assigned to this agent profile or person; me for yours",
                    ),
                    ("--open, --ready", "only open, or only ready, tasks"),
                    ("--on-deck", "the same as --ready"),
                    ("--done, --archived", "done or archived tasks instead"),
                    ("--deleted", "deleted tasks instead"),
                    (
                        "--status <list>",
                        "only these statuses, comma-separated: open, ready, started, blocked, review, done",
                    ),
                    ("--needs-you", "only blocked or review tasks waiting on you"),
                    (
                        "--in-motion",
                        "only started tasks, and blocked or review tasks waiting elsewhere",
                    ),
                    (
                        "--on <who>",
                        "only blocked or review tasks waiting on you, a task (T12), an agent (@pi), or other text",
                    ),
                    (
                        "-q, --search <words>",
                        "only tasks matching every word, like the board's search",
                    ),
                    (
                        "--since <when>",
                        "only tasks changed since a time, a day (2026-12-01), or an age (30m, 24h, 7d)",
                    ),
                ],
            ),
            group(
                "Arrange",
                &[
                    (
                        "--group <by>",
                        "group live tasks under each status: none, project (with --all), thread, or assignee",
                    ),
                    (
                        "--sort <by>",
                        "order live tasks: recent, project (with --all), thread, title, assignee, or due (earliest first, undated last)",
                    ),
                    ("--limit <n>", "at most n tasks"),
                    ("--offset <n>", "skip the first n tasks"),
                ],
            ),
            group(
                "Options",
                &[
                    ("--state-dir <dir>", "use another board store"),
                    ("--flag=<value>", "use = for a value that starts with -"),
                ],
            ),
            group(
                "Output",
                &[
                    ("--json", "print the rows as one JSON array, in listed order"),
                    (
                        "--compact",
                        "with --json: leave out ids, nulls, empty lists, and a task in full's history",
                    ),
                    (
                        "--fields <keys>",
                        "with --json: keep only these keys, comma-separated",
                    ),
                    (
                        "--include <parts>",
                        "with a task and --json: last-closed, history, history:<n>, past, argv, ids",
                    ),
                    (
                        "--format <f>",
                        "json, human, or tsv (one line per task: T<n>, status, project, thread, assignee, title)",
                    ),
                    ("--count", "print only the number of matching tasks"),
                    (
                        "--summary",
                        "print only the counts per status, and how many need you",
                    ),
                ],
            ),
        ],
        examples: vec![
            "tsk list".into(),
            "tsk list T12".into(),
            "tsk list T12 T13 --json --compact --include last-closed".into(),
            "tsk list --all --json".into(),
            "tsk list --all --needs-you --format tsv".into(),
            "tsk list --all --summary --json".into(),
            "tsk list --all --thread release --json".into(),
            "tsk list --all --group project --sort title".into(),
            "tsk list --archived --all".into(),
        ],
        refusals: vec!["unknown-project: a -p name shared by two or more projects".into()],
        exit: exit_line(
            "tasks listed",
            Some("a -p name matches more than one project"),
            true,
        ),
    })
}

pub fn added(result: FlagAddResult, json: bool) -> CliOutput {
    let stdout = match result {
        FlagAddResult::Created {
            id,
            number,
            title,
            project,
            project_title,
            assignee,
            shape,
        } if json => added_json(
            serde_json::json!({
                "outcome": "created",
                "id": id,
                "number": number,
                "title": title,
                "project": project,
                "assignee": assignee.as_ref().map(|assignee| &assignee.name),
                "assignee_kind": assignee.as_ref().map(|assignee| assignee.kind.name()),
            }),
            project_title,
            &shape,
        ),
        FlagAddResult::Existing {
            id,
            number,
            title,
            project,
            project_title,
            assignee,
            shape,
        } if json => added_json(
            serde_json::json!({
                "outcome": "existing",
                "id": id,
                "number": number,
                "title": title,
                "project": project,
                "assignee": assignee.as_ref().map(|assignee| &assignee.name),
                "assignee_kind": assignee.as_ref().map(|assignee| assignee.kind.name()),
            }),
            project_title,
            &shape,
        ),
        FlagAddResult::Created {
            number,
            title,
            assignee,
            ..
        } => format!(
            "added {}\n{}",
            terminal_text(&title),
            person_line(number, assignee.as_ref())
        ),
        FlagAddResult::Existing { .. } => "task already exists\n".into(),
    };
    CliOutput {
        stdout,
        stderr: String::new(),
        code: 0,
    }
}

/// The steps a created or matched task holds, as `tsk list T12 --json` names them.
fn added_steps(shape: &crate::cli::add::AddedShape) -> Vec<serde_json::Value> {
    shape
        .steps
        .iter()
        .map(|(short_id, text, done)| {
            serde_json::json!({ "short_id": short_id, "text": text, "done": done })
        })
        .collect()
}

/// One add outcome as a JSON line, with `project_title` only when the project has one, and
/// `status`, `after`, and `steps` only when the task is not a plain open task, so a plain add
/// keeps its receipt byte for byte.
fn added_json(
    mut value: serde_json::Value,
    project_title: Option<String>,
    shape: &crate::cli::add::AddedShape,
) -> String {
    if let Some(object) = value.as_object_mut() {
        if let Some(title) = project_title {
            object.insert("project_title".into(), serde_json::json!(title));
        }
        if shape.status != HumanStatus::Open {
            object.insert(
                "status".into(),
                serde_json::json!(status_name(shape.status)),
            );
        }
        if !shape.after.is_empty() {
            object.insert("after".into(), serde_json::json!(shape.after));
        }
        if !shape.steps.is_empty() {
            object.insert("steps".into(), serde_json::json!(added_steps(shape)));
        }
    }
    format!("{value}\n")
}

pub fn plan(result: crate::cli::add::PlanResult) -> CliOutput {
    let code = if result.has_failures() { 1 } else { 0 };
    CliOutput {
        stdout: format!(
            "{}\n",
            serde_json::to_string(&result).expect("plan result is serializable")
        ),
        stderr: String::new(),
        code,
    }
}

pub fn usage(reason: &str) -> CliOutput {
    usage_error("add", reason, ADD_USAGE)
}

pub fn list(
    results: Vec<ListResult>,
    output: &ListOutput,
    terminal_width: Option<usize>,
) -> CliOutput {
    let json = output.format == ListFormat::Json;
    let stdout = if output.count {
        let count: usize = results.iter().map(|result| result.rows.len()).sum();
        if json {
            format!("{}\n", serde_json::json!({ "count": count }))
        } else {
            format!("{count}\n")
        }
    } else if output.summary {
        list_summary(&results, json)
    } else {
        match output.format {
            ListFormat::Json => match list_agent_json(&results, output) {
                Ok(stdout) => stdout,
                Err(reason) => return list_usage(&reason, terminal_width),
            },
            ListFormat::Tsv => list_tsv(&results),
            ListFormat::Human => results
                .iter()
                .map(|result| list_human(result, terminal_width))
                .collect::<Vec<_>>()
                .join("\n"),
        }
    };
    CliOutput {
        stdout,
        stderr: String::new(),
        code: 0,
    }
}

/// `--summary`: how many tasks match, how many need you, and how many sit in each status.
fn list_summary(results: &[ListResult], json: bool) -> String {
    let rows = results.iter().flat_map(|result| &result.rows);
    let order = [
        HumanStatus::Open,
        HumanStatus::Ready,
        HumanStatus::Started,
        HumanStatus::Blocked,
        HumanStatus::Review,
        HumanStatus::Done,
    ];
    let mut counts = [0usize; 6];
    let (mut total, mut needs_you) = (0, 0);
    for row in rows {
        total += 1;
        needs_you += usize::from(row.needs_you);
        if let Some(slot) = order.iter().position(|status| *status == row.status) {
            counts[slot] += 1;
        }
    }
    // Done is listed only when a listing includes done tasks.
    let shown = |slot: usize| slot < 5 || counts[5] > 0;
    if json {
        let by_status: serde_json::Map<String, serde_json::Value> = order
            .iter()
            .enumerate()
            .filter(|(slot, _)| shown(*slot))
            .map(|(slot, status)| (status_name(*status).to_string(), counts[slot].into()))
            .collect();
        return format!(
            "{}\n",
            serde_json::json!({ "total": total, "needs_you": needs_you, "by_status": by_status })
        );
    }
    let mut line = format!("{total} tasks · {needs_you} need you");
    for (slot, status) in order.iter().enumerate().filter(|(slot, _)| shown(*slot)) {
        line.push_str(&format!(" · {} {}", counts[slot], status_name(*status)));
    }
    line.push('\n');
    line
}

/// `--format tsv`: `T<n>`, status, project or `desk`, thread, assignee and title per line,
/// `-` for an empty field. Control characters become spaces, so no field forges a row.
fn list_tsv(results: &[ListResult]) -> String {
    let rows: Vec<&ListRow> = results.iter().flat_map(|result| &result.rows).collect();
    let labels = distinct_scope_labels(rows.iter().map(|row| row.project.clone()), |path| {
        rows.iter()
            .find(|row| row.project.as_deref() == Some(path))
            .and_then(|row| row.project_title.clone())
    });
    let field = |text: &str| -> String {
        let clean: String = text
            .chars()
            .map(|c| if c.is_control() { ' ' } else { c })
            .collect();
        if clean.is_empty() {
            "-".into()
        } else {
            clean
        }
    };
    let mut out = String::new();
    for row in rows {
        let scope = labels
            .get(&row.project)
            .map(String::as_str)
            .unwrap_or("desk");
        out.push_str(&format!(
            "T{}\t{}\t{}\t{}\t{}\t{}\n",
            row.number,
            status_name(row.status),
            field(scope),
            field(row.thread.as_deref().unwrap_or("")),
            field(row.assignee.as_deref().unwrap_or("")),
            field(&row.title),
        ));
    }
    out
}

/// The keys a filtered `--json` row can carry, for `--fields`.
const ROW_FIELDS: &[&str] = &[
    "after",
    "archived",
    "assignee",
    "assignee_kind",
    "base",
    "before",
    "block",
    "due",
    "group",
    "id",
    "number",
    "project",
    "project_title",
    "review",
    "status",
    "steps_done",
    "steps_total",
    "thread",
    "title",
];

/// The keys a task in full can carry, for `--fields`.
const DIRECT_FIELDS: &[&str] = &[
    "activity",
    "activity_count",
    "after",
    "assignee",
    "assignee_kind",
    "base",
    "before",
    "block",
    "dispatch",
    "due",
    "id",
    "last_closed",
    "notes",
    "number",
    "past_blocks",
    "past_blocks_count",
    "past_reviews",
    "past_reviews_count",
    "project",
    "project_title",
    "review",
    "status",
    "steps",
    "steps_done",
    "steps_total",
    "thread",
    "title",
];

/// `tsk list --json`: the default schema unless `--compact`, `--fields` or `--include` asks
/// for less or more. A `--fields` name the output cannot carry is a usage error.
fn list_agent_json(results: &[ListResult], output: &ListOutput) -> Result<String, String> {
    let direct = results.iter().any(|result| result.direct.is_some());
    if !output.compact && output.fields.is_none() && output.include.is_empty() {
        return Ok(if direct {
            let rows: Vec<DirectRow<'_>> = results.iter().map(direct_row).collect();
            format!(
                "{}\n",
                serde_json::to_string(&rows).expect("direct list rows are serializable")
            )
        } else {
            list_json(&results[0])
        });
    }
    let valid = if direct { DIRECT_FIELDS } else { ROW_FIELDS };
    if let Some(fields) = &output.fields {
        if let Some(unknown) = fields.iter().find(|field| !valid.contains(&field.as_str())) {
            return Err(format!(
                "unknown --fields {unknown}, expected some of {}",
                valid.join(", ")
            ));
        }
    }
    let mut values: Vec<serde_json::Value> = if direct {
        results
            .iter()
            .map(|result| {
                let mut value = serde_json::to_value(direct_row(result))
                    .expect("direct list row is serializable");
                shape_direct(&mut value, result, output);
                value
            })
            .collect()
    } else {
        filtered_rows(&results[0])
            .iter()
            .map(|row| {
                let mut value = serde_json::to_value(row).expect("list row is serializable");
                if output.compact {
                    compact_row(&mut value);
                }
                value
            })
            .collect()
    };
    if let Some(fields) = &output.fields {
        for value in &mut values {
            if let Some(object) = value.as_object_mut() {
                object.retain(|key, _| fields.iter().any(|field| field == key));
            }
        }
    }
    Ok(format!("{}\n", serde_json::Value::Array(values)))
}

/// `--compact` on a filtered row: no UUID, no `assignee_kind`, no step counts on a task
/// without steps, and no null or empty value at any depth.
fn compact_row(value: &mut serde_json::Value) {
    let Some(object) = value.as_object_mut() else {
        return;
    };
    object.remove("id");
    object.remove("assignee_kind");
    if object
        .get("steps_total")
        .and_then(serde_json::Value::as_u64)
        == Some(0)
    {
        object.remove("steps_total");
        object.remove("steps_done");
    }
    drop_empty(value);
}

/// Remove null values and empty arrays from every object, depth first.
fn drop_empty(value: &mut serde_json::Value) {
    match value {
        serde_json::Value::Object(object) => {
            for child in object.values_mut() {
                drop_empty(child);
            }
            object.retain(|_, child| match child {
                serde_json::Value::Null => false,
                serde_json::Value::Array(items) => !items.is_empty(),
                _ => true,
            });
        }
        serde_json::Value::Array(items) => items.iter_mut().for_each(drop_empty),
        _ => {}
    }
}

/// A task in full under `--compact` and `--include`. `--compact` leaves out ids, the launch
/// argv, past records and activity, and counts what it left out; `--include` brings parts back.
fn shape_direct(value: &mut serde_json::Value, result: &ListResult, output: &ListOutput) {
    let include = output.include;
    let direct = result.direct.as_ref().expect("a task in full");
    let Some(object) = value.as_object_mut() else {
        return;
    };
    if let Some(Some(newest)) = include.history {
        if let Some(serde_json::Value::Array(activity)) = object.get_mut("activity") {
            activity.truncate(newest);
        }
    }
    if include.last_closed {
        if let Some(record) = last_closed_json(&direct.past_blocks) {
            object.insert("last_closed".into(), record);
        }
    }
    if !output.compact {
        return;
    }
    if !include.ids {
        object.remove("id");
        if let Some(serde_json::Value::Array(steps)) = object.get_mut("steps") {
            for step in steps {
                if let Some(step) = step.as_object_mut() {
                    step.remove("id");
                }
            }
        }
    }
    object.remove("assignee_kind");
    if object
        .get("steps_total")
        .and_then(serde_json::Value::as_u64)
        == Some(0)
    {
        object.remove("steps_total");
        object.remove("steps_done");
    }
    if !include.argv {
        if let Some(dispatch) = object
            .get_mut("dispatch")
            .and_then(|value| value.as_object_mut())
        {
            dispatch.remove("argv");
        }
    }
    let mut counted = |key: &str, keep: bool| {
        if keep {
            return;
        }
        let count = match object.remove(key) {
            Some(serde_json::Value::Array(items)) => items.len(),
            _ => 0,
        };
        if count > 0 {
            object.insert(format!("{key}_count"), count.into());
        }
    };
    counted("past_blocks", include.past);
    counted("past_reviews", include.past);
    counted("activity", include.history.is_some());
    drop_empty(value);
}

/// The most recently closed block or review round, with its kind, and a review's checks cut
/// to the failed ones.
fn last_closed_json(past: &[crate::domain::Block]) -> Option<serde_json::Value> {
    let record = past
        .iter()
        .filter(|record| record.closed_at.is_some())
        .max_by_key(|record| record.closed_at)?;
    let mut value = if record.is_review() {
        serde_json::to_value(ReviewJson::from(record))
    } else {
        serde_json::to_value(BlockJson::from(record))
    }
    .expect("closed record is serializable");
    if let Some(object) = value.as_object_mut() {
        object.insert(
            "kind".into(),
            if record.is_review() {
                "review"
            } else {
                "block"
            }
            .into(),
        );
        if let Some(serde_json::Value::Array(checks)) = object.get_mut("checks") {
            checks.retain(|check| {
                check.get("state").and_then(|state| state.as_str()) == Some("failed")
            });
        }
    }
    Some(value)
}

/// A dispatch record in `tsk list T12 --json`: the record as stored, plus the Herdr workspace
/// id under its original key for a Herdr dispatch, so scripts reading it keep working.
#[derive(serde::Serialize)]
struct DispatchJson<'a> {
    #[serde(flatten)]
    record: &'a crate::domain::Dispatch,
    #[serde(skip_serializing_if = "Option::is_none")]
    herdr_workspace_id: Option<&'a str>,
}

impl<'a> From<&'a crate::domain::Dispatch> for DispatchJson<'a> {
    fn from(record: &'a crate::domain::Dispatch) -> Self {
        Self {
            record,
            herdr_workspace_id: (record.host == crate::domain::AgentHost::Herdr)
                .then_some(record.session.as_str()),
        }
    }
}

/// A directly addressed task: its complete readable content in a stable field order.
#[derive(serde::Serialize)]
struct DirectRow<'a> {
    id: uuid::Uuid,
    number: u64,
    project: &'a Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    project_title: &'a Option<String>,
    status: HumanStatus,
    title: &'a str,
    notes: &'a Option<String>,
    steps: &'a [StepLine],
    steps_done: usize,
    steps_total: usize,
    assignee: &'a Option<String>,
    assignee_kind: Option<&'static str>,
    base: &'a Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    due: &'a Option<String>,
    thread: &'a Option<String>,
    after: &'a [crate::cli::list::AfterLink],
    before: &'a [u64],
    #[serde(skip_serializing_if = "Option::is_none")]
    dispatch: Option<DispatchJson<'a>>,
    #[serde(skip_serializing_if = "Option::is_none")]
    block: Option<BlockJson<'a>>,
    #[serde(skip_serializing_if = "Vec::is_empty")]
    past_blocks: Vec<BlockJson<'a>>,
    #[serde(skip_serializing_if = "Option::is_none")]
    review: Option<ReviewJson<'a>>,
    #[serde(skip_serializing_if = "Vec::is_empty")]
    past_reviews: Vec<ReviewJson<'a>>,
    activity: Vec<ActivityJson<'a>>,
}

fn direct_row(result: &ListResult) -> DirectRow<'_> {
    let direct = result
        .direct
        .as_ref()
        .expect("a direct result carries its task's details");
    let row = result
        .rows
        .first()
        .expect("direct task details imply one task row");
    let blocks = |record: &&crate::domain::Block| !record.is_review();
    let reviews = |record: &&crate::domain::Block| record.is_review();
    DirectRow {
        id: row.id,
        number: row.number,
        project: &row.project,
        project_title: &row.project_title,
        status: row.status,
        title: &row.title,
        notes: &direct.notes,
        steps: &direct.steps,
        steps_done: row.steps_done,
        steps_total: row.steps_total,
        assignee: &row.assignee,
        assignee_kind: row.assignee_kind,
        base: &row.base,
        due: &row.due,
        thread: &row.thread,
        after: &row.after,
        before: &row.before,
        dispatch: direct.dispatch.as_ref().map(DispatchJson::from),
        block: direct.block.as_ref().filter(blocks).map(BlockJson::from),
        past_blocks: direct
            .past_blocks
            .iter()
            .filter(blocks)
            .map(BlockJson::from)
            .collect(),
        review: direct.block.as_ref().filter(reviews).map(ReviewJson::from),
        past_reviews: direct
            .past_blocks
            .iter()
            .filter(reviews)
            .map(ReviewJson::from)
            .collect(),
        activity: direct
            .history
            .iter()
            .rev()
            .map(ActivityJson::from)
            .collect(),
    }
}

/// A filtered row, with its open block or review round shaped as in the task in full.
#[derive(serde::Serialize)]
struct FilteredRow<'a> {
    #[serde(flatten)]
    row: &'a crate::cli::list::ListRow,
    #[serde(skip_serializing_if = "Option::is_none")]
    block: Option<BlockJson<'a>>,
    #[serde(skip_serializing_if = "Option::is_none")]
    review: Option<ReviewJson<'a>>,
}

fn filtered_rows(result: &ListResult) -> Vec<FilteredRow<'_>> {
    result.rows.iter().map(filtered_row).collect()
}

fn filtered_row(row: &crate::cli::list::ListRow) -> FilteredRow<'_> {
    let record = row.record.as_ref();
    FilteredRow {
        row,
        block: record
            .filter(|record| !record.is_review())
            .map(BlockJson::from),
        review: record
            .filter(|record| record.is_review())
            .map(ReviewJson::from),
    }
}

/// One filtered row as `tsk list --json` prints it, before `--compact` or `--fields`.
pub(crate) fn list_row_value(row: &crate::cli::list::ListRow) -> serde_json::Value {
    serde_json::to_value(filtered_row(row)).expect("list row is serializable")
}

/// A filtered listing in the default schema. `to_value` orders every object's keys
/// alphabetically, at every depth; scripts and the pinned bytes depend on that order.
fn list_json(result: &ListResult) -> String {
    let value = serde_json::to_value(filtered_rows(result)).expect("list rows are serializable");
    format!("{value}\n")
}

/// One history event, newest first: when, who (`null` on an event an older store recorded),
/// what kind, and the kind's detail (`null` when it carries none).
#[derive(serde::Serialize)]
struct ActivityJson<'a> {
    #[serde(with = "crate::domain::time_serde")]
    at: std::time::SystemTime,
    by: Option<&'a str>,
    kind: crate::domain::TaskEventKind,
    detail: Option<&'a crate::domain::EventDetail>,
}

impl<'a> From<&'a crate::domain::TaskEvent> for ActivityJson<'a> {
    fn from(event: &'a crate::domain::TaskEvent) -> Self {
        Self {
            at: event.at,
            by: event.by.as_deref(),
            kind: event.kind,
            detail: event.detail.as_ref(),
        }
    }
}

/// The agent-facing block shape: deleted replies are left out, and `answered` says whether
/// the owner has the last word.
#[derive(serde::Serialize)]
struct BlockJson<'a> {
    why: Option<&'a str>,
    needs: Option<&'a str>,
    options: &'a [String],
    on: String,
    by: &'a str,
    #[serde(with = "crate::domain::time_serde")]
    at: std::time::SystemTime,
    edited: bool,
    replies: Vec<ReplyJson<'a>>,
    answered: bool,
    #[serde(
        skip_serializing_if = "Option::is_none",
        serialize_with = "serialize_closed_at"
    )]
    closed_at: Option<std::time::SystemTime>,
    #[serde(skip_serializing_if = "Option::is_none")]
    closed_by: Option<&'a str>,
}

/// The agent-facing review round: `feedback` is the reply thread (deleted entries left out),
/// `answered` says whether the owner has the last word, and a closed round says how it closed.
#[derive(serde::Serialize)]
struct ReviewJson<'a> {
    round: u32,
    done: Option<&'a str>,
    checks: Vec<CheckJson<'a>>,
    next: Option<&'a str>,
    on: String,
    by: &'a str,
    #[serde(with = "crate::domain::time_serde")]
    at: std::time::SystemTime,
    edited: bool,
    feedback: Vec<ReplyJson<'a>>,
    answered: bool,
    #[serde(
        skip_serializing_if = "Option::is_none",
        serialize_with = "serialize_closed_at"
    )]
    closed_at: Option<std::time::SystemTime>,
    #[serde(skip_serializing_if = "Option::is_none")]
    closed_by: Option<&'a str>,
    #[serde(skip_serializing_if = "Option::is_none")]
    resolution: Option<crate::domain::Resolution>,
}

impl<'a> From<&'a crate::domain::Block> for ReviewJson<'a> {
    fn from(block: &'a crate::domain::Block) -> Self {
        Self {
            round: block.round.max(1),
            done: block.done.as_deref(),
            checks: block
                .checks
                .iter()
                .map(|check| CheckJson {
                    text: &check.text,
                    state: check.state.name(),
                })
                .collect(),
            next: block.next.as_deref(),
            on: block.on.wire(),
            by: &block.by,
            at: block.at,
            edited: block.edited_at.is_some(),
            feedback: reply_json(block),
            answered: block.answered(),
            closed_at: block.closed_at,
            closed_by: block.closed_by.as_deref(),
            resolution: block.resolution,
        }
    }
}

/// A check with its state always spelled out: `open`, `passed` or `failed`.
#[derive(serde::Serialize)]
struct CheckJson<'a> {
    text: &'a str,
    state: &'static str,
}

fn reply_json(block: &crate::domain::Block) -> Vec<ReplyJson<'_>> {
    block
        .replies
        .iter()
        .filter(|reply| !reply.deleted)
        .map(|reply| ReplyJson {
            at: reply.at,
            by: &reply.by,
            text: &reply.text,
            edited: reply.edited,
            sent: reply.sent,
        })
        .collect()
}

#[derive(serde::Serialize)]
struct ReplyJson<'a> {
    #[serde(with = "crate::domain::time_serde")]
    at: std::time::SystemTime,
    by: &'a str,
    text: &'a str,
    #[serde(skip_serializing_if = "std::ops::Not::not")]
    edited: bool,
    #[serde(skip_serializing_if = "std::ops::Not::not")]
    sent: bool,
}

fn serialize_closed_at<S: serde::Serializer>(
    time: &Option<std::time::SystemTime>,
    serializer: S,
) -> Result<S::Ok, S::Error> {
    let time = time.expect("skipped when absent");
    crate::domain::time_serde::serialize(&time, serializer)
}

impl<'a> From<&'a crate::domain::Block> for BlockJson<'a> {
    fn from(block: &'a crate::domain::Block) -> Self {
        Self {
            why: block.why.as_deref(),
            needs: block.needs.as_deref(),
            options: &block.options,
            on: block.on.wire(),
            by: &block.by,
            at: block.at,
            edited: block.edited_at.is_some(),
            replies: reply_json(block),
            answered: block.answered(),
            closed_at: block.closed_at,
            closed_by: block.closed_by.as_deref(),
        }
    }
}

fn list_human(result: &ListResult, terminal_width: Option<usize>) -> String {
    let output_width = terminal_width.unwrap_or(usize::MAX);
    let groups: &[(Option<HumanStatus>, &str)] = match result.view {
        ListView::Open => &[
            (Some(HumanStatus::Started), "STARTED"),
            (Some(HumanStatus::Ready), "READY"),
            (Some(HumanStatus::Open), "OPEN"),
            (Some(HumanStatus::Blocked), "BLOCKED"),
            (Some(HumanStatus::Review), "REVIEW"),
            // Only `--status` with `done` brings done tasks into the live listing.
            (Some(HumanStatus::Done), "DONE"),
        ],
        ListView::Done => &[(None, "DONE")],
        ListView::Deleted => &[(None, "DELETED")],
        ListView::Archived => &[(None, "ARCHIVED")],
    };
    let mut output = String::new();
    let labels = result.include_scope.then(|| scope_labels(&result.rows));
    for (status, heading) in groups {
        let rows = result
            .rows
            .iter()
            .filter(|row| status.is_none_or(|status| row.status == status))
            .collect::<Vec<_>>();
        if rows.is_empty() {
            continue;
        }
        if !output.is_empty() {
            output.push('\n');
        }
        append_wrapped(&mut output, "", "", heading, output_width);
        if result.group != GroupBy::None {
            append_arranged_groups(
                &mut output,
                rows,
                result.group,
                labels.as_ref(),
                output_width,
            );
        } else if result.include_scope && result.sort != SortBy::Recent {
            // Sorted like the board's ungrouped section: one run per status, each row
            // naming its scope, so scope groups cannot undo the order.
            let labels = labels.as_ref().expect("scope labels");
            for row in rows {
                let scope =
                    terminal_text(labels.get(&row.project).expect("label for displayed scope"));
                append_row(
                    &mut output,
                    row,
                    " ",
                    output_width,
                    true,
                    true,
                    Some(&scope),
                );
            }
        } else if result.include_scope {
            append_scope_groups(
                &mut output,
                rows,
                labels.as_ref().expect("scope labels"),
                output_width,
            );
        } else {
            append_rows(
                &mut output,
                &rows,
                " ",
                output_width,
                result.direct.is_none(),
            );
            if let Some(direct) = result.direct.as_ref() {
                append_direct_details(
                    &mut output,
                    direct.notes.as_deref(),
                    &direct.steps,
                    rows[0],
                    " ",
                    output_width,
                );
                append_activity(&mut output, &direct.trail, " ", output_width);
            }
        }
    }
    output
}

/// `--group` sub-headings under one status: consecutive rows sharing a group label.
/// Rows drop the grouped dimension; across scopes a thread or assignee group names each
/// row's scope.
fn append_arranged_groups(
    output: &mut String,
    rows: Vec<&ListRow>,
    group: GroupBy,
    labels: Option<&BTreeMap<Option<String>, String>>,
    output_width: usize,
) {
    let mut start = 0;
    while start < rows.len() {
        let label = rows[start].group.as_deref().unwrap_or_default();
        let end = rows[start..]
            .iter()
            .position(|row| row.group.as_deref().unwrap_or_default() != label)
            .map_or(rows.len(), |offset| start + offset);
        append_wrapped(output, "  ", "  ", &terminal_text(label), output_width);
        let scope_labels = labels.filter(|_| group != GroupBy::Project);
        for row in &rows[start..end] {
            let suffix = scope_labels.map(|labels| {
                terminal_text(labels.get(&row.project).expect("label for displayed scope"))
            });
            append_row(
                output,
                row,
                "    ",
                output_width,
                group != GroupBy::Thread,
                group != GroupBy::Assignee,
                suffix.as_deref(),
            );
        }
        start = end;
    }
}

fn append_scope_groups(
    output: &mut String,
    rows: Vec<&ListRow>,
    labels: &BTreeMap<Option<String>, String>,
    output_width: usize,
) {
    let mut scopes = Vec::<(Option<&str>, Vec<&ListRow>)>::new();
    for row in rows {
        let scope = row.project.as_deref();
        match scopes
            .iter_mut()
            .find(|(group_scope, _)| *group_scope == scope)
        {
            Some((_, rows)) => rows.push(row),
            None => scopes.push((scope, vec![row])),
        }
    }
    for (scope, rows) in scopes {
        let label = terminal_text(
            labels
                .get(&scope.map(str::to_owned))
                .expect("label for displayed scope"),
        );
        append_wrapped(output, "  ", "  ", &label, output_width);
        append_rows(output, &rows, "    ", output_width, true);
    }
}

fn append_rows(
    output: &mut String,
    rows: &[&ListRow],
    indent: &str,
    output_width: usize,
    include_thread: bool,
) {
    for row in rows {
        append_row(
            output,
            row,
            indent,
            output_width,
            include_thread,
            include_thread,
            None,
        );
    }
}

/// One task row. `include_assignee` paints `@assignee` and `⎇ base`; `due` shows when either
/// flag does. Both flags drop out for a direct listing (detail blocks carry them) and each
/// drops out for the dimension a group names.
fn append_row(
    output: &mut String,
    row: &ListRow,
    indent: &str,
    output_width: usize,
    include_thread: bool,
    include_assignee: bool,
    scope: Option<&str>,
) {
    let mut content = terminal_text(&row.title);
    if include_assignee {
        if let Some(assignee) = row.assignee.as_deref() {
            content.push(' ');
            content.push_str(&crate::ui::render::assignee_handle(assignee));
        }
        if let Some(base) = row.base.as_deref() {
            content.push_str(" ⎇ ");
            content.push_str(&terminal_text(base));
        }
    }
    if include_thread || include_assignee {
        if let Some(due) = row.due.as_deref() {
            content.push_str(" due ");
            content.push_str(&terminal_text(due));
        }
    }
    if include_thread {
        if let Some(thread) = row.thread.as_deref() {
            content.push_str(" #");
            content.push_str(&terminal_text(thread));
        }
    }
    if row.archived.is_none() {
        if let Some(progress) =
            crate::ui::render::step_progress_label(row.status, row.steps_done, row.steps_total)
        {
            content.push_str(" · ");
            content.push_str(&progress);
        }
    }
    if let Some(scope) = scope {
        content.push_str(" · ");
        content.push_str(scope);
    }
    if let Some(mark) = row.archived {
        content.push_str(" · ");
        content.push_str(mark);
    }
    let first_prefix = format!("{indent}- {} ", row.number);
    let continuation_prefix = " ".repeat(first_prefix.len());
    append_wrapped(
        output,
        &first_prefix,
        &continuation_prefix,
        &content,
        output_width,
    );
    if let Some(why) = row.blocked_why.as_deref() {
        append_wrapped(
            output,
            &continuation_prefix,
            &continuation_prefix,
            &terminal_text(&format!("blocked: {why}")),
            output_width,
        );
    }
}

/// Direct detail is an ordered set of present blocks. Blank rows separate only
/// adjacent blocks that exist: notes, steps, assignee, base, then thread.
fn append_direct_details(
    output: &mut String,
    notes: Option<&str>,
    steps: &[StepLine],
    row: &ListRow,
    indent: &str,
    output_width: usize,
) {
    let assignee = row.assignee.as_deref();
    let base = row.base.as_deref();
    let thread = row.thread.as_deref();
    let mut has_prior = false;
    let detail_prefix = format!("{indent}  ");
    if let Some(notes) = notes {
        append_wrapped(output, &detail_prefix, &detail_prefix, notes, output_width);
        has_prior = true;
    }
    if !steps.is_empty() {
        if has_prior {
            output.push('\n');
        }
        append_step_lines(output, steps, indent, output_width);
        has_prior = true;
    }
    if let Some(assignee) = assignee {
        if has_prior {
            output.push('\n');
        }
        let assignee = crate::ui::render::assignee_handle(assignee);
        append_wrapped(
            output,
            &detail_prefix,
            &detail_prefix,
            &assignee,
            output_width,
        );
        has_prior = true;
    }
    if let Some(base) = base {
        if has_prior {
            output.push('\n');
        }
        let base = terminal_text(&format!("⎇ {base}"));
        append_wrapped(output, &detail_prefix, &detail_prefix, &base, output_width);
        has_prior = true;
    }
    if let Some(due) = row.due.as_deref() {
        if has_prior {
            output.push('\n');
        }
        let due = format!("due {}", terminal_text(due));
        append_wrapped(output, &detail_prefix, &detail_prefix, &due, output_width);
        has_prior = true;
    }
    for (word, numbers) in [
        (
            "after",
            row.after
                .iter()
                .map(|link| {
                    if link.done {
                        format!("T{} (done)", link.task)
                    } else {
                        format!("T{}", link.task)
                    }
                })
                .collect::<Vec<_>>(),
        ),
        (
            "before",
            row.before
                .iter()
                .map(|number| format!("T{number}"))
                .collect(),
        ),
    ] {
        if numbers.is_empty() {
            continue;
        }
        if has_prior {
            output.push('\n');
        }
        let line = format!("{word} {}", numbers.join(", "));
        append_wrapped(output, &detail_prefix, &detail_prefix, &line, output_width);
        has_prior = true;
    }
    if let Some(thread) = thread {
        if has_prior {
            output.push('\n');
        }
        let thread = terminal_text(&format!("#{thread}"));
        append_wrapped(
            output,
            &detail_prefix,
            &detail_prefix,
            &thread,
            output_width,
        );
    }
}

/// The latest paper-trail entries under an `activity` heading, newest first.
fn append_activity(
    output: &mut String,
    trail: &[crate::activity::TrailEntry],
    indent: &str,
    output_width: usize,
) {
    if trail.is_empty() {
        return;
    }
    let now = std::time::SystemTime::now();
    let prefix = format!("{indent}  ");
    output.push('\n');
    append_wrapped(output, &prefix, &prefix, "activity", output_width);
    for entry in trail.iter().take(crate::activity::LATEST) {
        append_wrapped(
            output,
            &format!("{prefix}  "),
            &format!("{prefix}  "),
            &terminal_text(&entry.line(now)),
            output_width,
        );
    }
    if trail.len() > crate::activity::LATEST {
        append_wrapped(
            output,
            &format!("{prefix}  "),
            &format!("{prefix}  "),
            &format!("+ {} earlier", trail.len() - crate::activity::LATEST),
            output_width,
        );
    }
}

/// One line per step: state and text, with continuation rows aligned under text.
fn append_step_lines(output: &mut String, steps: &[StepLine], indent: &str, output_width: usize) {
    for step in steps {
        let first_prefix = format!("{indent}  [{}] ", if step.done { 'x' } else { ' ' });
        let continuation_prefix = " ".repeat(first_prefix.len());
        append_wrapped(
            output,
            &first_prefix,
            &continuation_prefix,
            &terminal_text(&step.text),
            output_width,
        );
    }
}

/// Wrap list help and errors while preserving each logical line's leading
/// indentation. Redirected output is returned byte-for-byte.
fn wrap_list_document(text: &str, terminal_width: Option<usize>) -> String {
    let Some(output_width) = terminal_width else {
        return text.to_owned();
    };
    let lines = crate::ui::split_line_breaks(text).collect::<Vec<_>>();
    let has_trailing_break = text.ends_with('\n') || text.ends_with('\r');
    let mut output = String::new();
    for (index, line) in lines.iter().enumerate() {
        if has_trailing_break && index + 1 == lines.len() && line.is_empty() {
            continue;
        }
        let indent_len = line.bytes().take_while(|byte| *byte == b' ').count();
        let (prefix, content) = line.split_at(indent_len);
        append_wrapped(&mut output, prefix, prefix, content, output_width);
    }
    if !has_trailing_break {
        output.pop();
    }
    output
}

/// Append usage within one terminal width, keeping syntax groups intact.
fn append_usage_wrapped(
    output: &mut String,
    first_prefix: &str,
    continuation_prefix: &str,
    usage: &str,
    output_width: usize,
) {
    let tokens = usage_tokens(usage);
    let mut prefix = first_prefix;
    let mut line = String::new();
    for token in tokens {
        if line.is_empty() {
            line = token;
        } else if prefix.len() + line.len() + 1 + token.len() > output_width {
            output.push_str(prefix);
            output.push_str(line.trim_end());
            output.push('\n');
            prefix = continuation_prefix;
            line = token;
        } else {
            line.push(' ');
            line.push_str(&token);
        }
    }
    if !line.is_empty() {
        output.push_str(prefix);
        output.push_str(line.trim_end());
        output.push('\n');
    }
}

fn usage_tokens(usage: &str) -> Vec<String> {
    let mut tokens = Vec::new();
    let mut token = String::new();
    let mut bracket_depth = 0;
    let mut angle_depth = 0;
    for character in usage.chars() {
        match character {
            '[' => {
                bracket_depth += 1;
                token.push(character);
            }
            ']' => {
                bracket_depth -= 1;
                token.push(character);
            }
            '<' => {
                angle_depth += 1;
                token.push(character);
            }
            '>' => {
                angle_depth -= 1;
                token.push(character);
            }
            character if character.is_whitespace() && bracket_depth == 0 && angle_depth == 0 => {
                if !token.is_empty() {
                    tokens.push(std::mem::take(&mut token));
                }
            }
            _ => token.push(character),
        }
    }
    if !token.is_empty() {
        tokens.push(token);
    }

    let mut grouped = Vec::new();
    let mut index = 0;
    while index < tokens.len() {
        let mut group = tokens[index].clone();
        while index + 2 < tokens.len() && tokens[index + 1] == "|" {
            group.push_str(" | ");
            group.push_str(&tokens[index + 2]);
            index += 2;
        }
        grouped.push(group);
        index += 1;
    }
    grouped
}

fn append_help_wrapped(
    output: &mut String,
    first_prefix: &str,
    continuation_prefix: &str,
    text: &str,
    output_width: usize,
) {
    let mut wrapped = String::new();
    append_wrapped(
        &mut wrapped,
        first_prefix,
        continuation_prefix,
        text,
        output_width,
    );
    for line in wrapped.lines() {
        output.push_str(line.trim_end());
        output.push('\n');
    }
}

/// Append text within one terminal width. Prefixes are ASCII CLI chrome, so
/// their byte lengths are also their display widths.
fn append_wrapped(
    output: &mut String,
    first_prefix: &str,
    continuation_prefix: &str,
    text: &str,
    output_width: usize,
) {
    let content_width = output_width.saturating_sub(first_prefix.len()).max(1);
    for (index, row) in crate::ui::edit::wrap_text_lines(text, content_width)
        .into_iter()
        .enumerate()
    {
        output.push_str(if index == 0 {
            first_prefix
        } else {
            continuation_prefix
        });
        output.push_str(&row);
        output.push('\n');
    }
}

fn scope_labels(rows: &[ListRow]) -> BTreeMap<Option<String>, String> {
    distinct_scope_labels(rows.iter().map(|row| row.project.clone()), |path| {
        rows.iter()
            .find(|row| row.project.as_deref() == Some(path))
            .and_then(|row| row.project_title.clone())
    })
}

/// One distinct label per scope (`None` is the desk): a titled project's title, else its
/// basename, widened to the shortest unique path suffix where names collide
/// (`site-a/wordpress/wp-content`). A title never widens: titles are unique.
pub(crate) fn distinct_scope_labels(
    scopes: impl IntoIterator<Item = Option<String>>,
    title_of: impl Fn(&str) -> Option<String>,
) -> BTreeMap<Option<String>, String> {
    let mut entries = Vec::new();
    let mut empty_projects = 0;
    for scope in scopes {
        if entries
            .iter()
            .any(|entry: &ScopeLabel| entry.scope == scope)
        {
            continue;
        }
        let empty_number = if scope.as_deref().is_some_and(|path| path.trim().is_empty()) {
            empty_projects += 1;
            empty_projects
        } else {
            0
        };
        let title = scope.as_deref().and_then(&title_of);
        entries.push(ScopeLabel::new(scope, empty_number, title));
    }

    loop {
        let mut labels = BTreeMap::<String, Vec<usize>>::new();
        for (index, entry) in entries.iter().enumerate() {
            labels
                .entry(terminal_text(&entry.label()))
                .or_default()
                .push(index);
        }
        let duplicate_groups = labels
            .values()
            .filter(|indexes| indexes.len() > 1)
            .cloned()
            .collect::<Vec<_>>();
        if duplicate_groups.is_empty() {
            break;
        }

        let mut changed = false;
        for indexes in &duplicate_groups {
            for &index in indexes {
                changed |= entries[index].widen();
            }
        }
        if !changed {
            break;
        }
    }

    entries
        .into_iter()
        .map(|entry| {
            let label = entry.label();
            (entry.scope, label)
        })
        .collect()
}

struct ScopeLabel {
    scope: Option<String>,
    title: Option<String>,
    segments: Vec<String>,
    depth: usize,
    prefixed: bool,
    raw: bool,
    empty_number: usize,
}

impl ScopeLabel {
    fn new(scope: Option<String>, empty_number: usize, title: Option<String>) -> Self {
        let segments = scope
            .as_deref()
            .filter(|path| !path.trim().is_empty())
            .map(path_segments)
            .unwrap_or_default();
        Self {
            scope,
            title,
            depth: 1,
            segments,
            prefixed: false,
            raw: false,
            empty_number,
        }
    }

    fn label(&self) -> String {
        if let Some(title) = &self.title {
            return title.clone();
        }
        let mut label = match self.scope.as_deref() {
            None => "desk".into(),
            Some(path) if path.trim().is_empty() => {
                format!("project: <empty project {}>", self.empty_number)
            }
            Some(path) if self.raw => format!(
                "project: {}",
                serde_json::to_string(path).expect("scope path is serializable")
            ),
            Some(path) if self.segments.is_empty() => path.into(),
            Some(_) => {
                let start = self.segments.len().saturating_sub(self.depth);
                self.segments[start..].join("/")
            }
        };
        if self.prefixed && !self.raw {
            label = format!("project: {label}");
        }
        label
    }

    fn widen(&mut self) -> bool {
        if self.title.is_some()
            || self.scope.is_none()
            || self
                .scope
                .as_deref()
                .is_some_and(|path| path.trim().is_empty())
        {
            return false;
        }
        if self.depth < self.segments.len() {
            self.depth += 1;
            true
        } else if !self.prefixed {
            self.prefixed = true;
            true
        } else if !self.raw {
            self.raw = true;
            true
        } else {
            false
        }
    }
}

fn path_segments(path: &str) -> Vec<String> {
    path.split(|character| character == '/' || (cfg!(windows) && character == '\\'))
        .filter(|segment| !segment.is_empty())
        .map(str::to_owned)
        .collect()
}

pub fn steps_help() -> CliOutput {
    help(HelpDoc {
        usage: lines(STEPS_USAGE),
        purpose: "Add, toggle, rename, move, or remove one step on a task, or check or uncheck several.".into(),
        groups: vec![
            group(
                "Arguments",
                &[
                    ("<task>", "a task number or UUID"),
                    (
                        "<step-short-id>",
                        "the step's short_id from tsk list <task> --json, or any prefix of its id that only it has",
                    ),
                    (
                        "<text>",
                        "the step's text; put -- before text that starts with -, after any flags",
                    ),
                ],
            ),
            group(
                "Actions",
                &[
                    ("add", "add a step, at the bottom unless placed"),
                    ("toggle", "check or uncheck a step"),
                    (
                        "check, uncheck",
                        "tick or untick each step named; safe to repeat",
                    ),
                    ("rename", "replace a step's text"),
                    ("move", "move a step to a place"),
                    ("remove", "delete a step"),
                ],
            ),
            group(
                "Place",
                &[
                    ("--before <step-short-id>", "directly above that step"),
                    ("--after <step-short-id>", "directly below that step"),
                    ("--first", "at the top"),
                    ("--last", "at the bottom"),
                ],
            ),
            group("Options", &[("--state-dir <dir>", "use another board store")]),
            group(
                "Output",
                &[
                    ("--json", "print a JSON receipt of the change"),
                    ("--compact", "with --json: leave out null and empty fields"),
                ],
            ),
        ],
        examples: vec![
            "tsk steps T12 add \"Write the failing test\"".into(),
            "tsk steps T12 add \"Reproduce it\" --before a3".into(),
            "tsk steps T12 toggle a3".into(),
            "tsk steps T12 check a3 b7".into(),
            "tsk steps T12 rename a3 \"Write the failing test first\"".into(),
            "tsk steps T12 move a3 --first".into(),
        ],
        refusals: vec![
            "unknown-task, soft-deleted-task, empty-step-text, invalid-step-text".into(),
            "unknown-step, ambiguous-step, same-step".into(),
        ],
        exit: exit_line(
            "step created, toggled, renamed, moved, or removed",
            Some("step refusal, verify with list before retrying"),
            true,
        ),
    })
}

/// A write's `--json` receipt as one line; `compact` leaves out null and empty fields.
pub(crate) fn receipt(mut value: serde_json::Value, compact: bool) -> String {
    if compact {
        drop_empty(&mut value);
    }
    format!("{value}\n")
}

/// `--compact` on a command whose `--json` output already exists: every JSON line of stdout
/// loses its null and empty fields. Other lines pass through.
pub fn compact_stdout(mut output: CliOutput) -> CliOutput {
    output.stdout = output
        .stdout
        .lines()
        .map(
            |line| match serde_json::from_str::<serde_json::Value>(line) {
                Ok(value) => receipt(value, true),
                Err(_) => format!("{line}\n"),
            },
        )
        .collect();
    output
}

/// `tsk steps --json`: the action, the step after it, and the task's step counts.
pub fn steps_json(result: &crate::cli::steps::StepsDone, compact: bool) -> CliOutput {
    if let StepsResult::Checked { steps, done } = &result.action {
        let steps: Vec<serde_json::Value> = steps
            .iter()
            .map(|(short_id, text)| {
                serde_json::json!({ "short_id": short_id, "text": text, "done": done })
            })
            .collect();
        return CliOutput {
            stdout: receipt(
                serde_json::json!({
                    "number": result.number,
                    "action": if *done { "check" } else { "uncheck" },
                    "steps": steps,
                    "steps_done": result.steps_done,
                    "steps_total": result.steps_total,
                }),
                compact,
            ),
            stderr: String::new(),
            code: 0,
        };
    }
    let (action, short_id, text) = match &result.action {
        StepsResult::Added { short_id, text } => ("add", short_id, text),
        StepsResult::Toggled { short_id, text, .. } => ("toggle", short_id, text),
        StepsResult::Renamed { short_id, text } => ("rename", short_id, text),
        StepsResult::Moved { short_id, text, .. } => ("move", short_id, text),
        StepsResult::Removed { short_id, text } => ("remove", short_id, text),
        StepsResult::Checked { .. } => unreachable!("check receipts return above"),
    };
    let mut step = serde_json::json!({ "short_id": short_id, "text": text });
    if let Some(done) = result.done {
        step["done"] = done.into();
    }
    if let StepsResult::Moved {
        position, count, ..
    } = &result.action
    {
        step["position"] = (*position).into();
        step["of"] = (*count).into();
    }
    CliOutput {
        stdout: receipt(
            serde_json::json!({
                "number": result.number,
                "action": action,
                "step": step,
                "steps_done": result.steps_done,
                "steps_total": result.steps_total,
            }),
            compact,
        ),
        stderr: String::new(),
        code: 0,
    }
}

pub fn steps(result: crate::cli::steps::StepsDone) -> CliOutput {
    let stdout = match result.action {
        StepsResult::Added { short_id, text } => {
            format!("added {short_id} {}\n", terminal_text(&text))
        }
        StepsResult::Toggled {
            short_id,
            text,
            done,
        } => format!(
            "toggled {short_id} [{}] {}\n",
            if done { "x" } else { " " },
            terminal_text(&text)
        ),
        StepsResult::Renamed { short_id, text } => {
            format!("renamed {short_id} {}\n", terminal_text(&text))
        }
        StepsResult::Moved {
            short_id,
            text,
            position,
            count,
        } => format!(
            "moved {short_id} to {position}/{count} {}\n",
            terminal_text(&text)
        ),
        StepsResult::Removed { short_id, text } => {
            format!("removed {short_id} {}\n", terminal_text(&text))
        }
        StepsResult::Checked { steps, done } => steps
            .iter()
            .map(|(short_id, text)| {
                format!(
                    "{} {short_id} [{}] {}\n",
                    if done { "checked" } else { "unchecked" },
                    if done { "x" } else { " " },
                    terminal_text(text)
                )
            })
            .collect(),
    };
    CliOutput {
        stdout,
        stderr: String::new(),
        code: 0,
    }
}

pub fn steps_usage(reason: &str) -> CliOutput {
    let mut output = usage_error("steps", reason, STEPS_USAGE);
    output
        .stderr
        .push_str("place: --before <step-short-id> | --after <step-short-id> | --first | --last\n");
    output
}

/// Human tail for a task-verb refusal, painted after its stable code as
/// `code: message` so scripts branch on the code and people read the message.
fn task_refusal_message(code: &str, task: TaskAddress) -> String {
    let display = task.display();
    let message = match code {
        "unknown-task" => format!("{display} is not on the board"),
        "soft-deleted-task" => format!("{display} is deleted"),
        "empty-title" => "the title is empty".to_string(),
        "invalid-title" => "the title contains control characters".to_string(),
        "empty-step-text" => "the step text is empty".to_string(),
        "invalid-step-text" => "the step text contains control characters".to_string(),
        "unknown-step" => format!("no step on {display} matches that id"),
        "ambiguous-step" => format!("more than one step on {display} matches that id"),
        "text-too-long" => format!(
            "block and reply text is at most {} bytes",
            crate::domain::BLOCK_TEXT_MAX
        ),
        "invalid-blocker" => "--on must name another task on the board".to_string(),
        "not-blocked" => format!("{display} is not blocked or in review; nothing to reply to"),
        "empty-reply" => "the reply is empty".to_string(),
        "same-step" => "a step cannot be placed relative to itself".to_string(),
        "not-in-review" => format!("{display} has no open review round"),
        "unknown-check" => format!("{display}'s review round has no check at that position"),
        _ => return code.to_string(),
    };
    format!("{code}: {message}")
}

pub fn steps_rejected(error: StepsError, task: TaskAddress) -> CliOutput {
    let (detail, code) = match error {
        StepsError::Store(detail) => (detail, 3),
        other => (task_refusal_message(other.code(), task), 1),
    };
    CliOutput {
        stdout: String::new(),
        stderr: format!("tsk steps: {detail}\n"),
        code,
    }
}

pub fn checks_help() -> CliOutput {
    help(HelpDoc {
        usage: lines(CHECKS_USAGE),
        purpose: "Mark checks of a task's open review round.".into(),
        groups: vec![
            group(
                "Arguments",
                &[
                    ("<task>", "a task number or UUID"),
                    (
                        "<n>",
                        "the check's position, from 1, in tsk list <task> --json order",
                    ),
                    (
                        "<n>=<state>",
                        "one check and its state; several set together or not at all",
                    ),
                ],
            ),
            group(
                "Actions",
                &[("set", "set the check to open, passed, or failed")],
            ),
            group(
                "Options",
                &[("--state-dir <dir>", "use another board store")],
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
            "tsk checks T12 set 2 passed".into(),
            "tsk checks T12 set 1 failed".into(),
            "tsk checks T12 set 1=passed 2=passed 3=failed".into(),
        ],
        refusals: vec!["unknown-task, soft-deleted-task, not-in-review, unknown-check".into()],
        exit: exit_line(
            "check set, or it already had that state",
            Some("check refusal, nothing persisted"),
            true,
        ),
    })
}

/// `tsk checks --json`: the check that changed and every check of the round after it.
pub fn checks_json(result: &ChecksResult, compact: bool) -> CliOutput {
    let checks: Vec<serde_json::Value> = result
        .checks
        .iter()
        .enumerate()
        .map(|(index, (text, state))| {
            serde_json::json!({ "index": index + 1, "text": text, "state": state.name() })
        })
        .collect();
    CliOutput {
        stdout: receipt(
            serde_json::json!({
                "number": result.number,
                "check": result.position,
                "state": result.state.name(),
                "checks": checks,
            }),
            compact,
        ),
        stderr: String::new(),
        code: 0,
    }
}

/// `tsk checks T12 set 1=passed 2=failed --json`: each check set and every check after it.
pub fn checks_many_json(result: &ChecksResult, compact: bool) -> CliOutput {
    let set: Vec<serde_json::Value> = result
        .set
        .iter()
        .map(|(position, _, state)| serde_json::json!({ "check": position, "state": state.name() }))
        .collect();
    let checks: Vec<serde_json::Value> = result
        .checks
        .iter()
        .enumerate()
        .map(|(index, (text, state))| {
            serde_json::json!({ "index": index + 1, "text": text, "state": state.name() })
        })
        .collect();
    CliOutput {
        stdout: receipt(
            serde_json::json!({ "number": result.number, "set": set, "checks": checks }),
            compact,
        ),
        stderr: String::new(),
        code: 0,
    }
}

/// One `check <n> <state>: <text>` line per check the command set.
pub fn checks_many(result: ChecksResult) -> CliOutput {
    CliOutput {
        stdout: result
            .set
            .iter()
            .map(|(position, text, state)| {
                format!(
                    "check {position} {}: {}\n",
                    state.name(),
                    terminal_text(text)
                )
            })
            .collect(),
        stderr: String::new(),
        code: 0,
    }
}

pub fn checks(result: ChecksResult) -> CliOutput {
    CliOutput {
        stdout: format!(
            "check {} {}: {}\n",
            result.position,
            result.state.name(),
            terminal_text(&result.text)
        ),
        stderr: String::new(),
        code: 0,
    }
}

pub fn checks_usage(reason: &str) -> CliOutput {
    usage_error("checks", reason, CHECKS_USAGE)
}

pub fn checks_rejected(error: ChecksError, task: TaskAddress) -> CliOutput {
    let (detail, code) = match error {
        ChecksError::Store(detail) => (detail, 3),
        other => (task_refusal_message(other.code(), task), 1),
    };
    CliOutput {
        stdout: String::new(),
        stderr: format!("tsk checks: {detail}\n"),
        code,
    }
}

pub(crate) fn status_name(status: HumanStatus) -> &'static str {
    match status {
        HumanStatus::Open => "open",
        HumanStatus::Ready => "ready",
        HumanStatus::Started => "started",
        HumanStatus::Blocked => "blocked",
        HumanStatus::Review => "review",
        HumanStatus::Done => "done",
    }
}

pub fn dispatch_help() -> CliOutput {
    help(HelpDoc {
        usage: lines(DISPATCH_USAGE),
        purpose: "Launch the task's assigned agent in its own worktree and a Herdr workspace or Rex tab, then set the task started.".into(),
        groups: vec![
            group("Arguments", &[("<task>", "a task number or UUID")]),
            group(
                "Options",
                &[
                    (
                        "--again",
                        "relaunch a dispatched task, recreating its worktree if it was cleaned",
                    ),
                    (
                        "--base <branch>",
                        "start from this existing branch, for this launch only",
                    ),
                    (
                        "--show-prompt",
                        "print the command and prompt a dispatch would send; launch nothing",
                    ),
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
            "tsk dispatch T12".into(),
            "tsk dispatch T12 --base main".into(),
            "tsk dispatch T12 --again".into(),
            "tsk dispatch T12 --show-prompt".into(),
        ],
        refusals: vec![
            "unknown-task, soft-deleted-task, done-task, archived-task".into(),
            "no-assignee, unknown-agent, agent-config, already-dispatched, other-host".into(),
            "no-host, needs-git-project, unknown-base, no-default-base, host-failed".into(),
            "unsafe-state-dir; Windows: unsupported-platform".into(),
        ],
        exit: format!(
            "{} (code store-error)",
            exit_line(
                "task dispatched",
                Some("dispatch refused, nothing persisted"),
                true,
            )
        ),
    })
}

pub fn clean_help() -> CliOutput {
    help(HelpDoc {
        usage: lines(CLEAN_USAGE),
        purpose: "Remove a dispatched task's worktree, and inside Herdr or Rex its workspace or tab, without changing its status. The branch is deleted only when it is merged into the recorded base; with gh, a pull request merged at the branch tip counts.".into(),
        groups: vec![
            group("Arguments", &[("<task>", "a task number or UUID")]),
            group(
                "Options",
                &[
                    (
                        "--merge",
                        "first merge the task's pull request with gh, then set it done and clean",
                    ),
                    ("--state-dir <dir>", "use another board store"),
                ],
            ),
            group(
                "Output",
                &[
                    ("--json", "print the result as one JSON object"),
                    ("--compact", "with --json: leave out null and empty fields"),
                ],
            ),
        ],
        examples: vec![
            "tsk clean T12".into(),
            "tsk clean T12 --json".into(),
            "tsk clean T12 --merge".into(),
        ],
        refusals: vec![
            "unknown-task, not-dispatched, already-cleaned, dirty-worktree".into(),
            "worktree-mismatch, other-host, host-failed".into(),
            "Windows: files-in-use, path-too-long, removal-timed-out, partly-removed".into(),
            "--merge: gh-unavailable, no-pr, pr-not-open, pr-base-mismatch, merge-failed, merge-config".into(),
        ],
        exit: format!(
            "{} (code store-error)",
            exit_line(
                "dispatch cleaned, or its worktree was already missing",
                Some("cleanup refused, task and dispatch record unchanged"),
                true,
            )
        ),
    })
}

/// `--merge`'s first line: which PR merged and how, and a remote branch the merge left.
pub fn merged(merged: &crate::cli::clean::Merged) -> String {
    let outcome = &merged.outcome;
    let mut line = format!(
        "merged T{} pull request #{} ({})",
        merged.number,
        outcome.pr.number,
        outcome.method.name()
    );
    if let Some(note) = outcome.remote_note(&merged.record) {
        line.push_str(&format!(" · {note}"));
    }
    format!("{}\n", terminal_text(&line))
}

/// `--merge --json` after the merge, when the done save or the cleanup then failed: what
/// merged, whether the task is done, and the error (`stage` is `done` or `cleanup`).
pub fn merge_partial_json(
    merged: &crate::cli::clean::Merged,
    done: bool,
    stage: &str,
    code: &str,
    stderr: &str,
) -> String {
    let message = stderr
        .trim_end()
        .split_once(&format!("{code}: "))
        .map_or(stderr.trim_end(), |(_, message)| message);
    let value = serde_json::json!({
        "number": merged.number,
        "status": if done { Some("done") } else { None },
        "merge": merge_json(merged),
        "error": {"stage": stage, "code": code, "message": message},
    });
    format!("{value}\n")
}

fn merge_json(merged: &crate::cli::clean::Merged) -> serde_json::Value {
    let outcome = &merged.outcome;
    serde_json::json!({
        "pr": outcome.pr.number,
        "url": outcome.pr.url,
        "method": outcome.method.name(),
        "remote_branch": match outcome.remote_branch_left {
            Some(true) => Some("kept"),
            Some(false) => Some("deleted"),
            None => None,
        },
    })
}

/// A `--merge` that merged nothing: exit 3 when the store failed, 1 otherwise.
pub fn merge_rejected(verb: &str, refused: &crate::cli::clean::MergeRefused) -> CliOutput {
    verb_rejected(verb, refused.code(), refused.is_store(), &refused.message())
}

pub fn cleaned(result: CleanupResult, json: bool) -> CliOutput {
    cleaned_merged(result, None, json)
}

/// The cleanup result; after `--merge`, the JSON form also carries what merged.
pub fn cleaned_merged(
    result: CleanupResult,
    merged: Option<&crate::cli::clean::Merged>,
    json: bool,
) -> CliOutput {
    let (worktree, worktree_detail) = match result.worktree {
        WorktreeCleanup::Removed => ("removed", "removed"),
        WorktreeCleanup::Missing => ("missing", "already gone"),
    };
    let branch = match result.branch {
        BranchCleanup::Removed => "removed",
        BranchCleanup::Kept => "kept",
    };
    let (workspace, workspace_detail) = match result.workspace {
        WorkspaceCleanup::Removed => ("removed", "removed"),
        WorkspaceCleanup::Kept => ("kept", "kept"),
        WorkspaceCleanup::Missing => ("missing", "already closed"),
    };
    let branch_reason = result
        .branch_reason
        .map(|reason| reason.message(result.base.as_deref(), result.remote.as_deref()));
    let warning = crate::dispatch::join_warnings(result.warning, result.workspace_warning);
    let stdout = if json {
        format!("{}\n", {
            let mut value = serde_json::json!({
                "number": result.number,
                "title": result.title,
                "worktree": {"path": result.worktree_path, "outcome": worktree},
                "branch": {"name": result.branch_name, "outcome": branch, "reason": branch_reason},
                "workspace": {"id": result.workspace_id, "outcome": workspace},
                "warning": warning,
            });
            if let Some(merged) = merged {
                value["merge"] = merge_json(merged);
                value["status"] = serde_json::json!("done");
            }
            value
        })
    } else {
        let branch_detail = match branch_reason {
            Some(reason) => format!("{branch}, {}", terminal_text(&reason)),
            None => branch.to_string(),
        };
        let warning = warning
            .as_deref()
            .map(|warning| format!("warning: {}\n", terminal_text(warning)))
            .unwrap_or_default();
        format!(
            "{warning}cleaned T{}: worktree {} ({}), branch {} ({}), {} {} ({})\n",
            result.number,
            terminal_text(&result.worktree_path),
            worktree_detail,
            terminal_text(&result.branch_name),
            branch_detail,
            crate::domain::AgentHost::noun_of(&result.workspace_id),
            terminal_text(&result.workspace_id),
            workspace_detail,
        )
    };
    CliOutput {
        stdout,
        stderr: String::new(),
        code: 0,
    }
}

pub fn clean_usage(reason: &str) -> CliOutput {
    usage_error("clean", reason, CLEAN_USAGE)
}

pub fn clean_rejected(error: CleanupError, task: TaskAddress) -> CliOutput {
    let store = matches!(error, CleanupError::Store(_));
    let detail = match &error {
        CleanupError::UnknownTask => format!("{} is not on the board", task.display()),
        other => other.to_string(),
    };
    verb_rejected("clean", error.code(), store, &detail)
}

/// A dispatch or cleanup refusal: exit 3 when the store failed, 1 otherwise.
fn verb_rejected(verb: &str, refusal: &str, store: bool, detail: &str) -> CliOutput {
    CliOutput {
        stdout: String::new(),
        stderr: format!("tsk {verb}: {refusal}: {}\n", human_reason(detail)),
        code: if store { 3 } else { 1 },
    }
}

/// Where a dispatched agent runs, as a receipt's `dispatch` object.
pub(crate) fn dispatch_receipt(result: &DispatchResult) -> serde_json::Value {
    serde_json::json!({
        "assignee": result.assignee,
        "host": result.record.host,
        "session": result.record.session,
        "worktree": result.record.worktree,
        "branch": result.record.branch,
        "base": result.record.base,
    })
}

/// `tsk dispatch --json`: the task, now started, and where its agent runs.
pub fn dispatched_json(result: DispatchResult, compact: bool) -> CliOutput {
    let mut value = dispatch_receipt(&result);
    value["number"] = result.number.into();
    value["status"] = "started".into();
    CliOutput {
        stdout: receipt(value, compact),
        stderr: result
            .warning
            .map(|warning| format!("tsk dispatch: warning: {}\n", terminal_text(&warning)))
            .unwrap_or_default(),
        code: 0,
    }
}

pub fn dispatched(result: DispatchResult) -> CliOutput {
    CliOutput {
        stdout: format!(
            "dispatched T{} to @{} in {}\n",
            result.number,
            terminal_text(&result.assignee),
            terminal_text(&result.record.worktree)
        ),
        stderr: result
            .warning
            .map(|warning| format!("tsk dispatch: warning: {}\n", terminal_text(&warning)))
            .unwrap_or_default(),
        code: 0,
    }
}

/// `tsk dispatch --show-prompt`: the command line, the `env` names, then the prompt verbatim.
pub fn prompt_preview(preview: PromptPreview) -> CliOutput {
    let (prompt, command) = preview
        .argv
        .split_last()
        .expect("a rendered launch ends with its prompt");
    let command = command
        .iter()
        .map(|argument| {
            let argument = terminal_text(argument);
            if argument.is_empty() || argument.contains(char::is_whitespace) {
                format!("'{}'", argument.replace('\'', "'\\''"))
            } else {
                argument
            }
        })
        .collect::<Vec<_>>()
        .join(" ");
    let mut stdout = format!(
        "T{} for @{}, nothing launched\ncommand: {command}\nenv: {} (values not shown)\n",
        preview.number,
        terminal_text(&preview.assignee),
        terminal_text(&preview.env_names.join(", ")),
    );
    if preview.predicted {
        stdout.push_str("not dispatched yet: worktree and branch are what a dispatch would pick\n");
    }
    if preview.desk {
        stdout.push_str("desk task: a start only sets the status, so worktree, branch, and base stay unfilled\n");
    }
    stdout.push_str("prompt:\n");
    for line in prompt.split('\n') {
        stdout.push_str(&terminal_text(line));
        stdout.push('\n');
    }
    CliOutput {
        stdout,
        stderr: String::new(),
        code: 0,
    }
}

pub fn dispatch_usage(reason: &str) -> CliOutput {
    usage_error("dispatch", reason, DISPATCH_USAGE)
}

pub fn dispatch_rejected(error: DispatchError, task: TaskAddress) -> CliOutput {
    let store = matches!(error, DispatchError::Store(_));
    let detail = match &error {
        DispatchError::UnknownTask => format!("{} is not on the board", task.display()),
        other => other.to_string(),
    };
    verb_rejected("dispatch", error.code(), store, &detail)
}

pub fn status_help() -> CliOutput {
    help(HelpDoc {
        usage: lines(STATUS_USAGE),
        purpose: "Set a task's status. Starting an assigned task launches its agent, and done starts the ready tasks that wait on it. A block can carry a question, and a review what was done and what to check.".into(),
        groups: vec![
            group(
                "Arguments",
                &[
                    (
                        "<task>...",
                        "a task number or UUID; several change as one set",
                    ),
                    (
                        "<status>",
                        "open, ready, started (or start), blocked, review, or done",
                    ),
                ],
            ),
            group(
                "Started",
                &[
                    ("--no-dispatch", "only set the status: never launch or send"),
                    ("--again", "relaunch a dispatched task whose agent is gone"),
                    (
                        "--force",
                        "start even though tasks it runs after are not done",
                    ),
                    (
                        "--reply <text>",
                        "answer the open block or review in the same save; one task",
                    ),
                    ("--send", "with --reply: say whether the agent got it"),
                ],
            ),
            group(
                "Done",
                &[
                    ("--clean", "then clean its dispatch, if it has a live one"),
                    (
                        "--merge",
                        "first merge its pull request with gh, then set done and clean",
                    ),
                ],
            ),
            group(
                "Blocked",
                &[
                    ("--why <text>", "what stops the work"),
                    ("--needs <text>", "what would unblock it"),
                    ("--option <text>", "one suggested answer; repeat for more"),
                    (
                        "--on <who>",
                        "you (the default), another task such as T202, an agent profile, or any other text",
                    ),
                ],
            ),
            group(
                "Review",
                &[
                    ("--done <text>", "what was done"),
                    (
                        "--check <text>",
                        "one thing the reviewer should check; repeat for more",
                    ),
                    ("--next <text>", "what comes after"),
                    (
                        "--on <who>",
                        "you (the default), an agent profile, or any other text",
                    ),
                ],
            ),
            group(
                "Options",
                &[
                    ("--state-dir <dir>", "use another board store"),
                    ("--flag=<value>", "use = for a value that starts with -"),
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
            "tsk status T12 ready".into(),
            "tsk status T12 started --no-dispatch".into(),
            "tsk status T12 T205 ready".into(),
            "tsk status T12 started --reply \"Use the v2 endpoint\"".into(),
            "tsk status T12 done --merge".into(),
            "tsk status T12 blocked --why \"Which database?\" --option postgres".into(),
            "tsk status T12 blocked --why \"Needs the API\" --on T202".into(),
            "tsk status T12 review --done \"Opened PR #42\" --check \"tests pass\"".into(),
        ],
        refusals: vec![
            "unknown-task, soft-deleted-task, text-too-long, invalid-blocker".into(),
            "several tasks, or --reply: would-dispatch; --reply: not-blocked, empty-reply".into(),
            "started: after-not-done, agent-gone, other-host, needs-git-project, unknown-agent, agent-config, unknown-base, no-default-base, host-failed, unsafe-state-dir, and on Windows unsupported-platform".into(),
            "done --clean: the clean codes except not-dispatched and already-cleaned".into(),
            "done --merge: the --clean codes, not-dispatched, already-cleaned, gh-unavailable, no-pr, pr-not-open, pr-base-mismatch, merge-failed, merge-config".into(),
        ],
        exit: exit_line(
            "status set, or it already had the value",
            Some("status refusal, verify with list before retrying"),
            true,
        ),
    })
}

pub fn reply_help() -> CliOutput {
    help(HelpDoc {
        usage: lines(REPLY_USAGE),
        purpose: "Add a reply to a task's open block, or feedback to its open review round. Each run adds one, so read the task before retrying."
            .into(),
        groups: vec![
            group(
                "Arguments",
                &[
                    ("<task>", "a task number or UUID"),
                    ("<text>", "the reply; put -- before text that starts with -"),
                ],
            ),
            group(
                "Options",
                &[
                    (
                        "--send",
                        "also send this reply, and only it, to the task's running agent; the status stays",
                    ),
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
            "tsk reply T12 \"Use postgres\"".into(),
            "tsk reply T12 \"Use postgres\" --send".into(),
            "tsk reply T12 -- \"-5 degrees is fine\"".into(),
        ],
        refusals: vec![
            "unknown-task, soft-deleted-task, not-blocked, empty-reply, text-too-long".into(),
        ],
        exit: exit_line(
            "reply stored",
            Some("reply refusal, verify with list before retrying"),
            true,
        ),
    })
}

/// A stored reply, then whether `--send` reached the agent. Exit 0 either way: the reply is
/// on the task.
pub fn replied_and_sent(
    result: crate::cli::reply::ReplyResult,
    outcome: &crate::cli::reply::SendOutcome,
) -> CliOutput {
    let mut output = replied(result);
    output.stdout.push_str(&terminal_text(&outcome.line()));
    output.stdout.push('\n');
    output
}

/// `tsk reply --json`: the task, the record replied on, and with `--send` how delivery went.
pub fn replied_json(
    result: &crate::cli::reply::ReplyResult,
    outcome: Option<&crate::cli::reply::SendOutcome>,
    compact: bool,
) -> CliOutput {
    let mut value = serde_json::json!({
        "number": result.number,
        "kind": if result.review { "review" } else { "block" },
        "by": result.by,
    });
    if let Some(outcome) = outcome {
        value["sent"] = matches!(outcome, crate::cli::reply::SendOutcome::Sent { .. }).into();
        value["send_note"] = outcome.line().into();
    }
    CliOutput {
        stdout: receipt(value, compact),
        stderr: String::new(),
        code: 0,
    }
}

pub fn replied(result: crate::cli::reply::ReplyResult) -> CliOutput {
    CliOutput {
        stdout: format!(
            "replied T{} as {} {}\n",
            result.number,
            terminal_text(&crate::domain::display_name(&result.by)),
            terminal_text(&result.title)
        ),
        stderr: String::new(),
        code: 0,
    }
}

pub fn reply_usage(reason: &str) -> CliOutput {
    usage_error("reply", reason, REPLY_USAGE)
}

pub fn reply_rejected(error: crate::cli::reply::ReplyError, task: TaskAddress) -> CliOutput {
    let (detail, code) = match error {
        crate::cli::reply::ReplyError::Store(detail) => (detail, 3),
        other => (task_refusal_message(other.code(), task), 1),
    };
    CliOutput {
        stdout: String::new(),
        stderr: format!("tsk reply: {detail}\n"),
        code,
    }
}

/// What else a status change did, for its `--json` receipt.
#[derive(Default)]
pub struct StatusExtras {
    /// Tasks this done released to start.
    pub released: Vec<u64>,
    pub dispatch: Option<serde_json::Value>,
    /// Why an assigned start launched nothing.
    pub no_launch: Option<String>,
    /// How delivering the record's replies to the running agent went.
    pub delivered: Option<String>,
    /// `--clean`: the cleanup's own receipt, or `null` when nothing was left to clean.
    pub clean: Option<serde_json::Value>,
}

/// `tsk status --json`: the task's status before and after, and what else the change did.
pub fn status_json(result: &StatusResult, extras: StatusExtras, compact: bool) -> CliOutput {
    CliOutput {
        stdout: receipt(status_value(result, extras), compact),
        stderr: String::new(),
        code: 0,
    }
}

/// `tsk status T12 T205 <status> --json`: one receipt per task, each with what its own done
/// released and how its own delivery went.
pub fn status_many_json(many: crate::cli::status::ManyStatus, compact: bool) -> CliOutput {
    let values = many
        .results
        .iter()
        .map(|result| {
            status_value(
                result,
                StatusExtras {
                    released: many
                        .released
                        .iter()
                        .filter(|released| released.after == result.number)
                        .map(|released| released.number)
                        .collect(),
                    no_launch: many
                        .no_launch
                        .iter()
                        .find(|(number, _)| *number == result.number)
                        .map(|(_, reason)| reason.to_string()),
                    delivered: many
                        .delivered
                        .iter()
                        .find(|(number, _)| *number == result.number)
                        .map(|(_, line)| line.clone()),
                    ..Default::default()
                },
            )
        })
        .collect();
    let mut output = receipts(values, compact);
    output.stderr = released_warning_lines(&many.released);
    output
}

/// `tsk status T12 T205 <status>`: one row per task, its delivery or no-launch line under it,
/// then what a done released.
pub fn status_many(many: crate::cli::status::ManyStatus) -> CliOutput {
    let mut output = joined(many.results.iter().map(|result| {
        let mut output = status(result.clone());
        if let Some((_, reason)) = many
            .no_launch
            .iter()
            .find(|(number, _)| *number == result.number)
        {
            output.stdout.push_str(&format!("no launch: {reason}\n"));
        }
        if let Some((_, line)) = many
            .delivered
            .iter()
            .find(|(number, _)| *number == result.number)
        {
            output.stdout.push_str(&terminal_text(line));
            output.stdout.push('\n');
        }
        output
    }));
    if let Some(line) = crate::dispatch::released_message(&many.released) {
        output.stdout.push_str(&terminal_text(&line));
        output.stdout.push('\n');
    }
    output.stderr = released_warning_lines(&many.released);
    output
}

fn released_warning_lines(released: &[crate::dispatch::Released]) -> String {
    crate::dispatch::released_warnings(released)
        .into_iter()
        .map(|warning| terminal_text(&format!("tsk status: warning: {warning}\n")))
        .collect()
}

/// `tsk status T12 started --reply "…"`: the reply, the start, and how the replies went out.
pub fn status_replied(
    result: &StatusResult,
    reply: crate::cli::status::StartReply,
    json: bool,
    compact: bool,
) -> CliOutput {
    if json {
        let mut value = status_value(
            result,
            StatusExtras {
                no_launch: reply.no_launch.map(str::to_string),
                delivered: reply.delivered.clone(),
                ..Default::default()
            },
        );
        value["reply"] = serde_json::json!({
            "kind": if reply.review { "review" } else { "block" },
            "by": reply.by,
        });
        if let Some(outcome) = &reply.send {
            value["sent"] = matches!(outcome, crate::cli::reply::SendOutcome::Sent { .. }).into();
            value["send_note"] = outcome.line().into();
        }
        return CliOutput {
            stdout: receipt(value, compact),
            stderr: String::new(),
            code: 0,
        };
    }
    let mut stdout = format!(
        "replied T{} as {} {}\n",
        result.number,
        terminal_text(&crate::domain::display_name(&reply.by)),
        terminal_text(&result.title)
    );
    stdout.push_str(&status(result.clone()).stdout);
    if let Some(reason) = reply.no_launch {
        stdout.push_str(&format!("no launch: {reason}\n"));
    }
    match (&reply.delivered, &reply.send) {
        (Some(line), _) => {
            stdout.push_str(&terminal_text(line));
            stdout.push('\n');
        }
        (None, Some(outcome)) => {
            stdout.push_str(&terminal_text(&outcome.line()));
            stdout.push('\n');
        }
        (None, None) => {}
    }
    CliOutput {
        stdout,
        stderr: String::new(),
        code: 0,
    }
}

fn status_value(result: &StatusResult, extras: StatusExtras) -> serde_json::Value {
    let mut value = serde_json::json!({
        "number": result.number,
        "status": status_name(result.status),
        "previous": status_name(result.previous),
    });
    if !extras.released.is_empty() {
        value["released"] = extras.released.into();
    }
    if let Some(dispatch) = extras.dispatch {
        value["dispatch"] = dispatch;
    }
    if let Some(reason) = extras.no_launch {
        value["no_launch"] = reason.into();
    }
    if let Some(line) = extras.delivered {
        value["delivered"] = line.into();
    }
    if let Some(clean) = extras.clean {
        value["clean"] = clean;
    }
    value
}

pub fn status(result: StatusResult) -> CliOutput {
    CliOutput {
        stdout: format!(
            "status T{} {} {}\n",
            result.number,
            status_name(result.status),
            terminal_text(&result.title)
        ),
        stderr: String::new(),
        code: 0,
    }
}

/// A start that dispatched: the status line, then where the agent runs.
pub fn status_dispatched(result: StatusResult, dispatched: DispatchResult) -> CliOutput {
    let mut output = status(result);
    output.stdout.push_str(&format!(
        "dispatched T{} to @{} in {}\n",
        dispatched.number,
        terminal_text(&dispatched.assignee),
        terminal_text(&dispatched.record.worktree)
    ));
    if let Some(warning) = dispatched.warning {
        output.stderr = format!("tsk status: warning: {}\n", terminal_text(&warning));
    }
    output
}

pub fn status_usage(reason: &str) -> CliOutput {
    usage_error("status", reason, STATUS_USAGE)
}

pub fn status_rejected(error: StatusError, task: TaskAddress) -> CliOutput {
    let (detail, code) = match error {
        StatusError::Store(detail) => (detail, 3),
        StatusError::AfterNotDone(waiting) => (
            format!("after-not-done: {waiting}; --force starts it anyway"),
            1,
        ),
        StatusError::WouldDispatch(assignee) => (
            format!(
                "would-dispatch: starting {} launches @{}'s agent; start it on its own, or add --no-dispatch",
                task.display(),
                terminal_text(&assignee)
            ),
            1,
        ),
        StatusError::AgentGone(assignee) => (
            format!(
                "agent-gone: @{} is no longer running for {}; --again relaunches it, --no-dispatch only sets the status",
                terminal_text(&assignee),
                task.display()
            ),
            1,
        ),
        StatusError::Dispatch(error) => {
            let detail = match &error {
                DispatchError::UnknownTask => format!("{} is not on the board", task.display()),
                other => human_reason(&other.to_string()),
            };
            (
                format!(
                    "{}: {detail}; --no-dispatch only sets the status",
                    error.code()
                ),
                1,
            )
        }
        other => (task_refusal_message(other.code(), task), 1),
    };
    CliOutput {
        stdout: String::new(),
        stderr: format!("tsk status: {detail}\n"),
        code,
    }
}

pub fn edit_help() -> CliOutput {
    help(HelpDoc {
        usage: lines(EDIT_USAGE),
        purpose: "Change a task's title, notes, assignee, thread, dispatch base, due date, the tasks it runs after, or who its open block or review waits on. Scope stays as it is.".into(),
        groups: vec![
            group(
                "Arguments",
                &[(
                    "<task>...",
                    "a task number or UUID; several take --assignee, --unassign, --base, --clear-base, --after, --clear-after, and --on, as one set",
                )],
            ),
            group(
                "Options",
                &[
                    ("-t, --title <title>", "replace the title"),
                    ("-n, --notes <notes>", "replace the notes; blank clears them"),
                    (
                        "--append-notes <text>",
                        "add text below the notes after a blank line",
                    ),
                    (
                        "--assignee <name>",
                        "assign an agent profile from config.toml, me, or a person's name",
                    ),
                    ("--unassign", "clear the assignee"),
                    (
                        "--thread <name>",
                        "set or change the thread: letters, numbers, hyphens, dots",
                    ),
                    ("--clear-thread", "take the task off its thread"),
                    (
                        "--base <branch>",
                        "dispatch from this existing branch of the project",
                    ),
                    (
                        "--clear-base",
                        "dispatch from the project's default branch",
                    ),
                    (
                        "--due <date>",
                        "set the day it is due, as YYYY-MM-DD; no time of day",
                    ),
                    ("--clear-due", "remove the due date"),
                    (
                        "--after <task>",
                        "run after this task; repeat for more, replaces the list",
                    ),
                    ("--clear-after", "run after nothing"),
                    (
                        "--on <who>",
                        "who the open block or review waits on, as for tsk status",
                    ),
                    ("--state-dir <dir>", "use another board store"),
                    (
                        "--flag=<value>",
                        "use = for a value that starts with -: --title=<value>, --notes=<value>, --append-notes=<value>, --on=<value>",
                    ),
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
            "tsk edit T12 --title \"Fix timeout on slow connections\"".into(),
            "tsk edit T12 --assignee claude --base main".into(),
            "tsk edit T12 --thread auth".into(),
            "tsk edit T205 --after T202 --after T12".into(),
            "tsk edit T12 T205 --assignee claude".into(),
            "tsk edit T12 --on coordinator".into(),
        ],
        refusals: vec![
            "unknown-task, soft-deleted-task, empty-title, invalid-title, unknown-base, invalid-due".into(),
            "--on: not-blocked (nothing open to change), invalid-blocker, text-too-long".into(),
            "invalid-after: the task itself, one not on the board, or one already done".into(),
            "after-loop: the link would close a loop".into(),
        ],
        exit: exit_line(
            "fields written, or already had the values",
            Some("edit refusal, verify with list before retrying"),
            true,
        ),
    })
}

/// The line that makes a typed person visible, so a mistyped profile is caught:
/// `assigned T12 to @dana (not an agent profile)`. Empty for an agent, you, or no assignee.
fn person_line(number: u64, assignee: Option<&crate::domain::Assignee>) -> String {
    match assignee {
        Some(assignee) if assignee.is_person() && assignee.name != crate::domain::OWNER => {
            format!(
                "assigned T{number} to @{} (not an agent profile)\n",
                terminal_text(&assignee.name)
            )
        }
        _ => String::new(),
    }
}

/// `tsk edit --json`: the fields the command set, the title and status, and each set field's
/// value after the edit. Notes are named, not repeated.
pub fn edited_json(result: &EditResult, updated: &[&str], compact: bool) -> CliOutput {
    CliOutput {
        stdout: receipt(edited_value(result, updated), compact),
        stderr: String::new(),
        code: 0,
    }
}

/// `tsk edit T12 T205 --json`: one receipt per task.
pub fn edited_many_json(results: &[EditResult], updated: &[&str], compact: bool) -> CliOutput {
    receipts(
        results
            .iter()
            .map(|result| edited_value(result, updated))
            .collect(),
        compact,
    )
}

/// `tsk edit T12 T205`: one row per task.
pub fn edited_many(results: Vec<EditResult>) -> CliOutput {
    joined(results.into_iter().map(edited))
}

fn edited_value(result: &EditResult, updated: &[&str]) -> serde_json::Value {
    let after = &result.after;
    let mut value = serde_json::json!({
        "number": result.number,
        "updated": updated,
        "title": result.title,
        "status": after.status.map(status_name),
    });
    for field in updated {
        let field_value = match *field {
            "assignee" => serde_json::json!(after.assignee),
            "thread" => serde_json::json!(after.thread),
            "base" => serde_json::json!(after.base),
            "due" => serde_json::json!(after.due),
            "after" => serde_json::json!(after.after),
            "on" => serde_json::json!(after.on),
            _ => continue,
        };
        value[*field] = field_value;
    }
    value
}

pub fn edited(result: EditResult) -> CliOutput {
    CliOutput {
        stdout: format!(
            "edited T{} {}\n{}",
            result.number,
            terminal_text(&result.title),
            person_line(result.number, result.assignee.as_ref())
        ),
        stderr: String::new(),
        code: 0,
    }
}

pub fn edit_usage(reason: &str) -> CliOutput {
    usage_error("edit", reason, EDIT_USAGE)
}

pub fn edit_rejected(error: EditError, task: TaskAddress) -> CliOutput {
    let (detail, code) = match error {
        EditError::UnknownBase(detail) => (format!("unknown-base: {}", terminal_text(&detail)), 1),
        EditError::InvalidDue(detail) => (format!("invalid-due: {}", terminal_text(&detail)), 1),
        EditError::InvalidAfter(detail) => (format!("invalid-after: {detail}"), 1),
        EditError::AfterLoop(detail) => (format!("after-loop: {detail}"), 1),
        EditError::NotBlocked => (
            format!(
                "not-blocked: {} has no open block or review; nothing to change",
                task.display()
            ),
            1,
        ),
        EditError::AgentConfig(detail) => (detail, 2),
        EditError::Store(detail) => (detail, 3),
        other => (task_refusal_message(other.code(), task), 1),
    };
    CliOutput {
        stdout: String::new(),
        stderr: format!("tsk edit: {detail}\n"),
        code,
    }
}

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

pub fn backup_usage(reason: &str) -> CliOutput {
    usage_error("backup", reason, BACKUP_USAGE)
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

pub fn capture_usage(reason: &str) -> CliOutput {
    usage_error("capture", reason, CAPTURE_USAGE)
}

pub fn restore_usage(reason: &str) -> CliOutput {
    usage_error("restore", reason, RESTORE_USAGE)
}

pub fn trash_usage(reason: &str) -> CliOutput {
    usage_error("trash", reason, TRASH_USAGE)
}

/// `--fields` for a watch: a filtered row's keys. `change` is always printed.
pub(crate) fn check_watch_fields(fields: &[String]) -> Result<(), String> {
    match fields
        .iter()
        .find(|field| *field != "change" && !ROW_FIELDS.contains(&field.as_str()))
    {
        Some(unknown) => Err(format!(
            "unknown --fields {unknown}, expected some of {}",
            ROW_FIELDS.join(", ")
        )),
        None => Ok(()),
    }
}

pub fn watch_help() -> CliOutput {
    help(HelpDoc {
        usage: lines(WATCH_USAGE),
        purpose: "Wait until a matching task changes, then print what changed.".into(),
        groups: vec![
            group(
                "Arguments",
                &[(
                    "<task>...",
                    "task numbers or UUIDs: watch only these; takes filters but no scope flag",
                )],
            ),
            group(
                "Tasks",
                &[(
                    "scope, filters",
                    "as tsk list: -p, --desk, --all, --thread, --no-thread, --assignee, --open, --ready, --done, --archived, --status, --needs-you, --in-motion, --on, -q",
                )],
            ),
            group(
                "Options",
                &[
                    ("--once", "required: print one change, then exit"),
                    (
                        "--immediate",
                        "if tasks already match, print them at once as matched; with a task, needs a filter",
                    ),
                    (
                        "--timeout <secs>",
                        "give up after this many seconds, 0 to 3600 (240)",
                    ),
                    (
                        "--interval-ms <ms>",
                        "check every ms, 1 to 1000; default 100, slowing to 1000",
                    ),
                    ("--state-dir <dir>", "use another board store"),
                    ("--flag=<value>", "use = for a value that starts with -"),
                ],
            ),
            group(
                "Output",
                &[
                    (
                        "--json",
                        "one object: event (changed, matched, or timeout) and tasks",
                    ),
                    ("--compact", "with --json: rows as list --compact prints them"),
                    (
                        "--fields <keys>",
                        "with --json: keep only these row keys, and change",
                    ),
                ],
            ),
        ],
        examples: vec![
            "tsk watch --once --json --all --needs-you".into(),
            "tsk watch --once --json --compact --all --needs-you --immediate".into(),
            "tsk watch --once --json T12 --needs-you --immediate".into(),
            "tsk watch --once --all --status review --timeout 600".into(),
        ],
        refusals: vec!["unknown-project: a -p name shared by two or more projects".into()],
        exit: exit_line(
            "a change, the tasks already matching, or the timeout",
            Some("a -p name matches more than one project"),
            true,
        ),
    })
}

pub fn watch_usage(reason: &str) -> CliOutput {
    usage_error("watch", reason, WATCH_USAGE)
}

pub fn watch_rejected(error: ListError) -> CliOutput {
    match error {
        ListError::Store(detail) => CliOutput {
            stdout: String::new(),
            stderr: format!("tsk watch: {}\n", human_reason(&detail)),
            code: 3,
        },
        ListError::UnknownTask(task) => watch_usage(&format!("unknown task {}", task.display())),
        ListError::UnknownProject(detail) => CliOutput {
            stdout: String::new(),
            stderr: format!("tsk watch: unknown-project: {}\n", terminal_text(&detail)),
            code: 1,
        },
    }
}

/// A watch's end: one JSON object, or one line per task (`timeout` alone on a timeout).
pub fn watch_event(event: &crate::cli::watch::WatchEvent, output: &ListOutput) -> CliOutput {
    use crate::cli::watch::WatchEvent;
    let (name, changes) = match event {
        WatchEvent::Changed(changes) => ("changed", changes.as_slice()),
        WatchEvent::Matched(changes) => ("matched", changes.as_slice()),
        WatchEvent::Timeout => ("timeout", &[][..]),
    };
    let stdout = if output.format == ListFormat::Json {
        let tasks: Vec<serde_json::Value> = changes
            .iter()
            .map(|change| {
                let mut value = change.row.clone();
                if output.compact {
                    compact_row(&mut value);
                }
                if let Some(object) = value.as_object_mut() {
                    if let Some(fields) = &output.fields {
                        object.retain(|key, _| fields.iter().any(|field| field == key));
                    }
                    object.insert("change".into(), change.kind.name().into());
                }
                value
            })
            .collect();
        let value = if matches!(event, WatchEvent::Timeout) {
            serde_json::json!({ "event": name })
        } else {
            serde_json::json!({ "event": name, "tasks": tasks })
        };
        format!("{value}\n")
    } else if changes.is_empty() {
        format!("{name}\n")
    } else {
        changes
            .iter()
            .map(|change| {
                format!(
                    "{} T{} {} {}\n",
                    change.kind.name(),
                    change.number,
                    status_name(change.status),
                    terminal_text(&change.title)
                )
            })
            .collect()
    };
    CliOutput {
        stdout,
        stderr: String::new(),
        code: 0,
    }
}

pub fn trash_restored(result: TrashRestoreResult) -> CliOutput {
    CliOutput {
        stdout: match result.renumbered_from {
            None => format!(
                "restored {} {}\n",
                result.identifier,
                terminal_text(&result.title)
            ),
            Some(was) => format!(
                "restored {} {} (was T{was}: another task holds that number)\n",
                result.identifier,
                terminal_text(&result.title)
            ),
        },
        stderr: String::new(),
        code: 0,
    }
}

pub fn trash_rejected(error: TrashCliError) -> CliOutput {
    let (detail, code) = match error {
        TrashCliError::Store(detail) => (detail, 3),
        TrashCliError::NotInTrash(detail) => (detail, 1),
    };
    CliOutput {
        stdout: String::new(),
        stderr: format!("tsk trash: {detail}\n"),
        code,
    }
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
            "tsk {verb} <task>... [--json] [--compact] [--state-dir <dir>]"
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
                &[("--state-dir <dir>", "use another board store")],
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
        refusals: vec!["unknown-task, soft-deleted-task".into()],
        exit: exit_line(success, Some("unknown or deleted task"), true),
    })
}

pub fn archive_usage(verb: &str, reason: &str) -> CliOutput {
    let usage = format!("tsk {verb} <task>... [--json] [--compact] [--state-dir <dir>]");
    usage_error(verb, reason, &[usage.as_str()])
}

pub fn project_help() -> CliOutput {
    help(HelpDoc {
        usage: lines(PROJECT_USAGE),
        purpose: "Archive, unarchive, or title a whole project. Its tasks keep their statuses."
            .into(),
        groups: vec![
            group(
                "Arguments",
                &[
                    ("<name>", "a project title, basename, or path"),
                    ("<title>", "the name the project shows under, unique"),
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
                ],
            ),
            group(
                "Options",
                &[
                    ("--clear", "with title: remove the title"),
                    ("--state-dir <dir>", "use another board store"),
                ],
            ),
        ],
        examples: vec![
            "tsk project archive atlas".into(),
            "tsk project unarchive atlas".into(),
            "tsk project title ~/sites/a/wp-content \"Site A\"".into(),
        ],
        refusals: vec![
            "no project named <name> has tasks".into(),
            "project <name> is ambiguous: <paths>".into(),
            "title: unknown-project, title-taken, invalid-title".into(),
        ],
        exit: exit_line(
            "project archived, unarchived, or titled, or already was",
            Some("no project of that name has tasks, the name is ambiguous, or the title refuses"),
            true,
        ),
    })
}

pub fn project_usage(reason: &str) -> CliOutput {
    usage_error("project", reason, PROJECT_USAGE)
}

pub fn project_titled(result: ProjectTitleResult) -> CliOutput {
    let folder = crate::scope::project_basename(&result.path);
    let stdout = match &result.title {
        Some(title) => format!(
            "titled project {} ({})\n",
            terminal_text(title),
            terminal_text(&result.path)
        ),
        None => format!(
            "cleared title of project {} ({})\n",
            terminal_text(folder),
            terminal_text(&result.path)
        ),
    };
    CliOutput {
        stdout,
        stderr: String::new(),
        code: 0,
    }
}

pub fn project_title_rejected(error: ProjectTitleError) -> CliOutput {
    let code = error.code();
    let (detail, exit) = match error {
        ProjectTitleError::Store(detail) => (detail, 3),
        ProjectTitleError::UnknownProject(detail)
        | ProjectTitleError::TitleTaken(detail)
        | ProjectTitleError::InvalidTitle(detail) => (format!("{code}: {detail}"), 1),
    };
    CliOutput {
        stdout: String::new(),
        stderr: format!("tsk project: {}\n", terminal_text(&detail)),
        code: exit,
    }
}

pub fn project_archived(result: ProjectResult, verb: &str) -> CliOutput {
    let past = if verb == "archive" {
        "archived"
    } else {
        "unarchived"
    };
    CliOutput {
        stdout: format!("{past} project {}\n", terminal_text(&result.name)),
        stderr: String::new(),
        code: 0,
    }
}

/// `tsk archive --json` / `tsk unarchive --json`.
pub fn archived_json(result: &ArchiveResult, compact: bool) -> CliOutput {
    CliOutput {
        stdout: receipt(
            serde_json::json!({ "number": result.number, "archived": result.archived }),
            compact,
        ),
        stderr: String::new(),
        code: 0,
    }
}

/// Several tasks' receipts as one JSON array, in the order given.
fn receipts(values: Vec<serde_json::Value>, compact: bool) -> CliOutput {
    CliOutput {
        stdout: receipt(serde_json::Value::Array(values), compact),
        stderr: String::new(),
        code: 0,
    }
}

/// Lines of several outputs, one after the other.
fn joined(outputs: impl IntoIterator<Item = CliOutput>) -> CliOutput {
    let mut joined = CliOutput {
        stdout: String::new(),
        stderr: String::new(),
        code: 0,
    };
    for output in outputs {
        joined.stdout.push_str(&output.stdout);
        joined.stderr.push_str(&output.stderr);
    }
    joined
}

/// `tsk archive T12 T205 --json`: one receipt per task.
pub fn archived_many_json(results: &[ArchiveResult], compact: bool) -> CliOutput {
    receipts(
        results
            .iter()
            .map(|result| serde_json::json!({ "number": result.number, "archived": result.archived }))
            .collect(),
        compact,
    )
}

/// `tsk archive T12 T205`: one row per task.
pub fn archived_many(results: Vec<ArchiveResult>, verb: &str) -> CliOutput {
    joined(results.into_iter().map(|result| archived(result, verb)))
}

pub fn archived(result: ArchiveResult, verb: &str) -> CliOutput {
    // The row reads in the past tense: `archived T7 title` / `unarchived T7 title`.
    let past = if verb == "archive" {
        "archived"
    } else {
        "unarchived"
    };
    CliOutput {
        stdout: format!(
            "{past} T{} {}\n",
            result.number,
            terminal_text(&result.title)
        ),
        stderr: String::new(),
        code: 0,
    }
}

pub fn archive_rejected(error: ArchiveCliError, verb: &str) -> CliOutput {
    // Task-verb refusals name the invoked verb (`tsk archive:` / `tsk unarchive:`);
    // project refusals keep their own prefix.
    let error_code = error.code();
    let (verb, detail, code) = match error {
        ArchiveCliError::Store(detail) => (verb.to_string(), detail, 3),
        ArchiveCliError::UnknownTask(detail) | ArchiveCliError::SoftDeleted(detail) => {
            (verb.to_string(), format!("{error_code}: {detail}"), 1)
        }
        ArchiveCliError::UnknownProject(detail) => {
            ("project".to_string(), terminal_text(&detail), 1)
        }
    };
    CliOutput {
        stdout: String::new(),
        stderr: format!("tsk {verb}: {detail}\n"),
        code,
    }
}

pub fn list_usage(reason: &str, terminal_width: Option<usize>) -> CliOutput {
    let usage = usage_error("list", reason, LIST_USAGE);
    CliOutput {
        stderr: wrap_list_document(&usage.stderr, terminal_width),
        ..usage
    }
}

pub fn list_rejected(error: ListError, terminal_width: Option<usize>) -> CliOutput {
    match error {
        ListError::Store(detail) => CliOutput {
            stdout: String::new(),
            stderr: wrap_list_document(
                &format!("tsk list: {}\n", human_reason(&detail)),
                terminal_width,
            ),
            code: 3,
        },
        // A well-formed address that addresses no task: the invocation is wrong, not the store.
        ListError::UnknownTask(task) => {
            list_usage(&format!("unknown task {}", task.display()), terminal_width)
        }
        ListError::UnknownProject(detail) => CliOutput {
            stdout: String::new(),
            stderr: wrap_list_document(
                &format!("tsk list: unknown-project: {}\n", terminal_text(&detail)),
                terminal_width,
            ),
            code: 1,
        },
    }
}

pub fn rejected(error: AddError) -> CliOutput {
    let (detail, code) = match &error {
        AddError::UnknownProject(detail) => {
            (format!("unknown-project: {}", terminal_text(detail)), 1)
        }
        AddError::ProjectArchived(name) => {
            let name = terminal_text(name);
            (
                format!(
                    "project-archived: project {name} is archived. Use --desk, -p <other project>, or tsk project unarchive {name}"
                ),
                1,
            )
        }
        AddError::UnknownBase(detail) => (format!("unknown-base: {}", terminal_text(detail)), 1),
        AddError::InvalidDue(detail) => (format!("invalid-due: {}", terminal_text(detail)), 1),
        AddError::InvalidAfter(detail) => (format!("invalid-after: {}", terminal_text(detail)), 1),
        AddError::InvalidStepText => (
            "invalid-step-text: a --step contains control characters".into(),
            1,
        ),
        AddError::EmptyStepText => ("empty-step-text: a --step is empty".into(), 1),
        AddError::AgentConfig(detail) => (detail.clone(), 2),
        AddError::Store(detail) => (detail.clone(), 3),
        other => (other.code().into(), 1),
    };
    CliOutput {
        stdout: String::new(),
        stderr: format!("tsk add: {detail}\n"),
        code,
    }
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
        purpose: "Open quick capture in this terminal. A save or a discard exits.".into(),
        groups: vec![group(
            "Options",
            &[("--state-dir <dir>", "use another board store")],
        )],
        examples: vec!["tsk capture".into()],
        refusals: Vec::new(),
        exit: exit_line(
            "saved or discarded",
            Some("the terminal could not open it"),
            false,
        ),
    })
}

const GUIDE_USAGE: &[&str] = &["tsk guide [worker | refine | dispatch]"];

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

pub fn guide_usage(reason: &str) -> CliOutput {
    usage_error("guide", reason, GUIDE_USAGE)
}

pub fn setup_agent_listed(json: bool) -> CliOutput {
    if json {
        return match crate::setup_agent::detection_json() {
            Ok(text) => CliOutput {
                stdout: text,
                stderr: String::new(),
                code: 0,
            },
            Err(error) => setup_error(&error.to_string(), 1),
        };
    }
    CliOutput {
        stdout: crate::setup_agent::list_text(),
        stderr: String::new(),
        code: 0,
    }
}

/// Plain probe output for installers (`--skill-states`, `herdr --check`).
pub fn setup_probe(text: String) -> CliOutput {
    CliOutput {
        stdout: text,
        stderr: String::new(),
        code: 0,
    }
}

pub fn setup_agent_detected_ids(ids: Vec<String>) -> CliOutput {
    CliOutput {
        stdout: if ids.is_empty() {
            String::new()
        } else {
            format!("{}\n", ids.join(" "))
        },
        stderr: String::new(),
        code: 0,
    }
}

pub fn setup_agent_written(
    target: &crate::setup_agent::Target,
    outcome: &crate::setup_agent::InstallOutcome,
    json: bool,
    hint: bool,
) -> CliOutput {
    if json {
        let mut payload =
            setup_agent_payload(outcome.kind(), Some(target.name()), Some(&outcome.path()));
        payload["skills_root"] = outcome.skills_root().display().to_string().into();
        payload["skills"] = skill_paths_json(outcome);
        return CliOutput {
            stdout: format!("{payload}\n"),
            stderr: String::new(),
            code: 0,
        };
    }
    CliOutput {
        stdout: format!("{}\n", installed_skills_text(outcome)),
        stderr: coordinator_hint(hint),
        code: 0,
    }
}

/// After a default run that left tsk-coordinator out: how to add it.
fn coordinator_hint(hint: bool) -> String {
    if hint {
        "hint: add tsk-coordinator with --coordinator, or both skills with --all\n".into()
    } else {
        String::new()
    }
}

pub fn setup_agent_exists(
    target: &crate::setup_agent::Target,
    path: &std::path::Path,
    json: bool,
) -> CliOutput {
    if json {
        return setup_agent_json("exists", Some(target.name()), Some(path), 1);
    }
    CliOutput {
        stdout: String::new(),
        stderr: "tsk setup: skill-exists\n".into(),
        code: 1,
    }
}

pub fn setup_agent_batch(
    result: crate::setup_agent::BatchResult,
    json: bool,
    hint: bool,
) -> CliOutput {
    if json {
        let payload = serde_json::json!({
            "outcome": if result.declined {
                "declined"
            } else if result.none_detected {
                "none-detected"
            } else if result.applied.is_empty()
                && result.skipped_current.is_empty()
                && !result.not_installed.is_empty()
            {
                // `--installed` with no skill on disk anywhere: nothing is current.
                "not-installed"
            } else if result.applied.is_empty() {
                "current"
            } else {
                "batch"
            },
            "applied": result.applied.iter().map(|(id, outcome)| serde_json::json!({
                "id": id,
                "kind": outcome.kind(),
                "path": outcome.path().display().to_string(),
                "skills_root": outcome.skills_root().display().to_string(),
                "skills": skill_paths_json(outcome),
            })).collect::<Vec<_>>(),
            "skipped_current": result.skipped_current,
            "not_installed": result.not_installed,
            "blocked": result.blocked,
            "declined": result.declined,
            "none_detected": result.none_detected,
        });
        return CliOutput {
            stdout: format!("{payload}\n"),
            stderr: batch_blocked_error(&result.blocked),
            code: u8::from(!result.blocked.is_empty()),
        };
    }
    // One summary row per agent on stdout, for the interactive and scripted paths alike.
    let mut stdout = String::new();
    for (id, outcome) in &result.applied {
        // Skill roots follow HOME and agent-directory overrides, so a control
        // character in the path must not reach the terminal.
        stdout.push_str(&format!("    {id:<8} {}\n", installed_skills_text(outcome)));
    }
    for id in &result.skipped_current {
        stdout.push_str(&format!("    {id:<8} current\n"));
    }
    for id in &result.not_installed {
        stdout.push_str(&format!("    {id:<8} not installed\n"));
    }
    for id in &result.blocked {
        stdout.push_str(&format!("    {id:<8} blocked (symlink)\n"));
    }
    if result.none_detected && stdout.is_empty() {
        stdout.push_str("No agent skill roots detected.\n");
    }
    CliOutput {
        stdout,
        stderr: format!(
            "{}{}",
            coordinator_hint(hint),
            batch_blocked_error(&result.blocked)
        ),
        code: u8::from(!result.blocked.is_empty()),
    }
}

fn batch_blocked_error(blocked: &[String]) -> String {
    if blocked.is_empty() {
        String::new()
    } else {
        format!(
            "tsk setup: blocked agent skill roots: {}\n",
            blocked.join(", ")
        )
    }
}

/// `<skills root>  (tsk-cli, tsk-coordinator)`: the folder and every skill written there.
fn installed_skills_text(outcome: &crate::setup_agent::InstallOutcome) -> String {
    format!(
        "{}  ({})",
        terminal_text(&outcome.skills_root().display().to_string()),
        outcome.skill_names()
    )
}

fn skill_paths_json(outcome: &crate::setup_agent::InstallOutcome) -> serde_json::Value {
    outcome
        .skill_paths()
        .iter()
        .map(|path| path.display().to_string())
        .collect::<Vec<_>>()
        .into()
}

fn setup_agent_payload(
    outcome: &str,
    target: Option<&str>,
    path: Option<&std::path::Path>,
) -> serde_json::Value {
    serde_json::json!({
        "outcome": outcome,
        "target": target,
        "path": path.map(|value| value.display().to_string()),
    })
}

fn setup_agent_json(
    outcome: &str,
    target: Option<&str>,
    path: Option<&std::path::Path>,
    code: u8,
) -> CliOutput {
    CliOutput {
        stdout: format!("{}\n", setup_agent_payload(outcome, target, path)),
        stderr: String::new(),
        code,
    }
}
pub fn setup_error(reason: &str, code: u8) -> CliOutput {
    // Agent-skill reasons can carry user text (a `--skill-dir` path, for one), so every
    // control character is escaped, newlines included. The fixed usage text is the one
    // reason that legitimately spans two lines.
    let rendered = if reason == crate::setup_agent::USAGE {
        reason.to_string()
    } else {
        terminal_text(reason)
    };
    CliOutput {
        stdout: String::new(),
        stderr: format!("tsk setup: {rendered}\n"),
        code,
    }
}
/// `tsk setup herdr` failures. Those reasons are built from fixed text, paths tsk chose,
/// and Herdr's own output, which `setup::herdr` already escapes per line so its
/// diagnostics keep their line breaks; nothing in them is typed by the user.
pub fn setup_herdr_error(reason: &str, code: u8) -> CliOutput {
    let rendered = reason
        .split('\n')
        .map(terminal_text)
        .collect::<Vec<_>>()
        .join("\n");
    CliOutput {
        stdout: String::new(),
        stderr: format!("tsk setup: {rendered}\n"),
        code,
    }
}
pub fn setup(result: crate::setup::SetupResult) -> CliOutput {
    let mut stdout = String::new();
    if let Some(backup) = result.backup {
        stdout.push_str(&format!(
            "    Config backup:\n        {}\n",
            terminal_text(&backup.display().to_string())
        ));
    }
    // The content-addressed plugin root is not something users act on; it stays in
    // error messages, where `plugin unlink` or a manual look needs it.
    let shortcuts: Vec<String> = result
        .shortcuts
        .iter()
        .map(|(keys, label)| format!("{} {label}", terminal_text(keys)))
        .collect();
    if shortcuts.is_empty() {
        stdout.push_str("    Shortcuts:      none bound\n");
    } else {
        stdout.push_str(&format!("    Shortcuts:      {}\n", shortcuts.join(", ")));
    }
    if result.declined_conflicts {
        stdout.push_str("Declined conflicts were left unchanged.\n");
    }
    stdout.push_str(
        "\nReload Herdr (herdr server reload-config) or restart it to apply the shortcuts.\n",
    );
    CliOutput {
        stdout,
        stderr: String::new(),
        code: 0,
    }
}

pub fn setup_rex(result: crate::setup::rex::RexSetupResult) -> CliOutput {
    let mut stdout = format!(
        "    Rex config:     {}\n",
        terminal_text(&result.config.display().to_string())
    );
    if let Some(backup) = result.backup {
        stdout.push_str(&format!(
            "    Config backup:\n        {}\n",
            terminal_text(&backup.display().to_string())
        ));
    }
    let shortcuts: Vec<String> = result
        .shortcuts
        .iter()
        .map(|(keys, label)| format!("{} {label}", terminal_text(keys)))
        .collect();
    if shortcuts.is_empty() {
        stdout.push_str("    Shortcuts:      none bound\n");
    } else {
        stdout.push_str(&format!("    Shortcuts:      {}\n", shortcuts.join(", ")));
    }
    if result.declined_conflicts {
        stdout.push_str("Declined conflicts were left unchanged.\n");
    }
    for (key, label, source) in &result.shadowed {
        stdout.push_str(&format!(
            "{} {label} is taken by a later binding at {}. Move require(\"tsk\") to the end of init.lua, then run tsk setup rex again.\n",
            terminal_text(key),
            terminal_text(source)
        ));
    }
    stdout.push_str("\nRex reloaded its config; the shortcuts work in every Rex pane.\n");
    CliOutput {
        stdout,
        stderr: String::new(),
        code: 0,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::path::PathBuf;

    #[test]
    fn dispatch_refusal_lists_use_host_neutral_codes() {
        for (verb, output, codes) in [
            ("dispatch", dispatch_help(), &["no-host", "host-failed"][..]),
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

    #[cfg(windows)]
    #[test]
    fn path_labels_split_windows_and_unix_separators() {
        assert_eq!(path_segments(r"C:\work\tsk"), ["C:", "work", "tsk"]);
        assert_eq!(path_segments("/work/tsk"), ["work", "tsk"]);
    }

    #[cfg(unix)]
    #[test]
    fn path_labels_keep_a_literal_unix_backslash() {
        assert_eq!(path_segments(r"/work/tsk\name"), ["work", r"tsk\name"]);
    }

    /// A reply or feedback entry that went out on its own carries `sent: true`, like
    /// `edited: true`; one that did not leaves both off. Deleted entries stay out.
    #[test]
    fn reply_json_marks_sent_entries_and_omits_the_rest() {
        use crate::domain::{Block, BlockDraft, Reply, OWNER};
        let at = std::time::SystemTime::UNIX_EPOCH;
        let entry = |text: &str, edited, deleted, sent| Reply {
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
        let output =
            setup_agent_written(&crate::setup_agent::Target::Claude, &outcome, false, false);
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
        assert!(output.stderr.starts_with(
            "hint: add tsk-coordinator with --coordinator, or both skills with --all\n"
        ));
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
}
