//! Help screens, usage lines, and help wrapping for CLI commands.

use super::list_human::append_wrapped;
use crate::cli::CliOutput;

/// One command's `--help`. Every command uses one set of group headings, in this order:
/// `Arguments` (positional values), `Actions` (subcommands), flag groups named for what they
/// select or the status they go with (`Scope`, `Filters`, `Arrange`, `Place`, `Started`,
/// `Done`, `Blocked`, `Review`), `Options` (every other flag), then `Output`. Examples fit on
/// one 80-column line, so none wraps mid-command.
pub(super) struct HelpDoc {
    pub(super) usage: Vec<String>,
    pub(super) purpose: String,
    pub(super) groups: Vec<HelpGroup>,
    pub(super) examples: Vec<String>,
    pub(super) refusals: Vec<String>,
    pub(super) exit: String,
}

pub(super) struct HelpGroup {
    heading: String,
    options: Vec<(String, String)>,
}

impl HelpDoc {
    pub(super) fn render(self) -> String {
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

pub(super) fn help(doc: HelpDoc) -> CliOutput {
    CliOutput {
        stdout: doc.render(),
        stderr: String::new(),
        code: 0,
    }
}

pub(super) fn group(heading: &str, options: &[(&str, &str)]) -> HelpGroup {
    HelpGroup {
        heading: heading.into(),
        options: options
            .iter()
            .map(|(flag, text)| ((*flag).into(), (*text).into()))
            .collect(),
    }
}

/// Usage lines shared by a command's `--help` and its usage errors, so the two never disagree.
pub(super) const ADD_USAGE: &[&str] = &[
    "tsk add -t <title> [-n <notes>] [-p <project> | --desk] [--thread <name>] [--assignee <name> | --unassign] [--base <branch> | --clear-base] [--checkout worktree|branch | --clear-checkout] [--env <name> | --clear-env] [--due <date>] [--step <text>]... [--after <task>]... [--status open|ready] [--json] [--compact] [--home <name>] [--state-dir <dir>]",
    "tsk add [--file <path|->] [--home <name>] [--state-dir <dir>]",
];
pub(super) const LIST_USAGE: &[&str] = &[
    "tsk list [-p <project> | --desk | --all] [--thread <name> | --no-thread] [--assignee <name>] [--env <name>] [--open | --ready | --on-deck | --done | --deleted | --archived] [--status <list>] [--needs-you | --in-motion] [--on <who>] [-q <words>] [--since <when>] [--group <by>] [--sort <by>] [--limit <n>] [--offset <n>] [--json] [--compact] [--fields <keys>] [--format tsv] [--count | --summary] [--home <name> | --all-homes] [--state-dir <dir>]",
    "tsk list <task>... [--json] [--compact] [--include <parts>] [--fields <keys>] [--format tsv] [--home <name>] [--state-dir <dir>]",
];
pub(super) const STATUS_USAGE: &[&str] = &[
    "tsk status <task>... <status> [--json] [--compact] [--home <name>] [--state-dir <dir>]",
    "tsk status <task>... started [--no-dispatch | --again] [--force]",
    "tsk status <task> started --reply <text> [--send]",
    "tsk status <task> done [--clean | --merge]",
    "tsk status <task> blocked [--why <text>] [--needs <text>] [--option <text>]... [--artifact <url|path>]... [--on <who>]",
    "tsk status <task> review [--done <text>] [--check <text>]... [--next <text>] [--artifact <url|path>]... [--on <who>]",
];
pub(super) const EDIT_USAGE: &[&str] = &[
    "tsk edit <task>... [--title <title>] [--notes <notes> | --append-notes <text>] [--assignee <name> | --unassign] [--thread <name> | --clear-thread] [--base <branch> | --clear-base] [--checkout worktree|branch | --clear-checkout] [--env <name> | --clear-env] [--due <date> | --clear-due] [--after <task>]... [--clear-after] [--on <who>] [--json] [--compact] [--home <name>] [--state-dir <dir>]",
];
pub(super) const STEPS_USAGE: &[&str] = &[
    "tsk steps <task> add <text> [<place>] [--json] [--compact] [--home <name>] [--state-dir <dir>]",
    "tsk steps <task> toggle <step-short-id> [--json] [--compact] [--home <name>] [--state-dir <dir>]",
    "tsk steps <task> check|uncheck <step-short-id>... [--json] [--compact] [--home <name>] [--state-dir <dir>]",
    "tsk steps <task> rename <step-short-id> <text> [--json] [--compact] [--home <name>] [--state-dir <dir>]",
    "tsk steps <task> move <step-short-id> <place> [--json] [--compact] [--home <name>] [--state-dir <dir>]",
    "tsk steps <task> remove <step-short-id> [--json] [--compact] [--home <name>] [--state-dir <dir>]",
];
pub(super) const CHECKS_USAGE: &[&str] = &[
    "tsk checks <task> set <n> open|passed|failed [--json] [--compact] [--home <name>] [--state-dir <dir>]",
    "tsk checks <task> set <n>=<state>... [--json] [--compact] [--home <name>] [--state-dir <dir>]",
];
pub(super) const ARTIFACTS_USAGE: &[&str] = &[
    "tsk artifacts <task> [--json] [--compact] [--home <name>] [--state-dir <dir>]",
    "tsk artifacts <task> add <url|path> [--label <text>] [--json] [--compact] [--home <name>] [--state-dir <dir>]",
    "tsk artifacts <task> remove <n> [--json] [--compact] [--home <name>] [--state-dir <dir>]",
];
pub(super) const REPLY_USAGE: &[&str] =
    &["tsk reply <task> <text> [--send] [--json] [--compact] [--home <name>] [--state-dir <dir>]"];
pub(super) const DISPATCH_USAGE: &[&str] = &[
    "tsk dispatch <task> [--again] [--base <branch>] [--json] [--compact] [--state-dir <dir>]",
    "tsk dispatch <task> --show-prompt [--base <branch>] [--state-dir <dir>]",
];
pub(super) const APPROVE_USAGE: &[&str] = &[
    "tsk approve <task> [--again | --clean] [--confirm <digest>] [--home <name>] [--state-dir <dir>]",
    "tsk approve <task> --merge --pr <number> --head <commit> [--method merge|squash|rebase] [--confirm <digest>] [--home <name>] [--state-dir <dir>]",
    "tsk approve <task> --withdraw [--home <name>] [--state-dir <dir>]",
    "tsk approve --key [--home <name>] [--state-dir <dir>]",
];
pub(super) const CLEAN_USAGE: &[&str] =
    &["tsk clean <task> [--merge] [--json] [--compact] [--state-dir <dir>]"];
pub(super) const PROJECT_USAGE: &[&str] = &[
    "tsk project archive <name> [--home <name>] [--state-dir <dir>]",
    "tsk project unarchive <name> [--home <name>] [--state-dir <dir>]",
    "tsk project title <name> <title> [--home <name>] [--state-dir <dir>]",
    "tsk project title <name> --clear [--home <name>] [--state-dir <dir>]",
    "tsk project link <name> [<path>] [--home <name>] [--state-dir <dir>]",
    "tsk project add <title> [<path>] [--home <name>] [--state-dir <dir>]",
];
pub(super) const SERVE_USAGE: &[&str] = &[
    "tsk serve --tailscale-serve [--https-port <n>] [--port <n>] [--state-dir <dir>]",
    "tsk serve --stdio [--state-dir <dir>]",
    "tsk serve pair --name <name> --role read-only|worker|editor|owner [--state-dir <dir>]",
    "tsk serve pair --name <name> --runner [--state-dir <dir>]",
    "tsk serve devices [--json] [--compact] [--state-dir <dir>]",
    "tsk serve revoke <name> [--runner] [--state-dir <dir>]",
];
pub(super) const RUNNER_USAGE: &[&str] = &[
    "tsk runner enroll [--state-dir <dir>]",
    "tsk runner trust <owner-key> [--remove] [--state-dir <dir>]",
    "tsk runner project <project> [<path>] [--state-dir <dir>]",
    "tsk runner project <project> --remove [--state-dir <dir>]",
    "tsk runner start [--host herdr|rex] [--state-dir <dir>]",
    "tsk runner status [--json] [--compact] [--state-dir <dir>]",
];
pub(super) const JOIN_USAGE: &[&str] = &[
    "tsk join <https-url> [--home <name>] [--replace] [--state-dir <dir>]",
    "tsk join --ssh <target> [--tsk <path>] [--home <name>] [--replace] [--state-dir <dir>]",
];
pub(super) const HOME_USAGE: &[&str] = &[
    "tsk home list [--json] [--compact] [--state-dir <dir>]",
    "tsk home name <name> [--state-dir <dir>]",
    "tsk home default <name> | --clear [--state-dir <dir>]",
    "tsk home rename <old> <new> [--state-dir <dir>]",
    "tsk home forget <name> [--state-dir <dir>]",
];
pub(super) const SYNC_USAGE: &[&str] = &[
    "tsk sync [--json] [--home <name> | --all-homes] [--state-dir <dir>]",
    "tsk sync status [--json] [--home <name> | --all-homes] [--state-dir <dir>]",
    "tsk sync resolve <number> --keep-mine | --keep-home | --drop [--json] [--home <name>] [--state-dir <dir>]",
];
pub(super) const TRASH_USAGE: &[&str] = &["tsk trash restore <task> [--state-dir <dir>]"];
pub(super) const WATCH_USAGE: &[&str] = &[
    "tsk watch --once [-p <project> | --desk | --all] [--thread <name> | --no-thread] [--assignee <name>] [--env <name>] [--open | --ready | --done | --archived] [--status <list>] [--needs-you | --in-motion] [--on <who>] [-q <words>] [--immediate] [--timeout <secs>] [--interval-ms <ms>] [--json] [--compact] [--fields <keys>] [--home <name>] [--state-dir <dir>]",
    "tsk watch --once <task>... [--status <list>] [--needs-you | --in-motion] [--on <who>] [-q <words>] [--immediate] [--timeout <secs>] [--interval-ms <ms>] [--json] [--compact] [--fields <keys>] [--home <name>] [--state-dir <dir>]",
];
pub(super) const BACKUP_USAGE: &[&str] = &[
    "tsk backup setup [--repo <name>] [--state-dir <dir>]",
    "tsk backup [now] [--state-dir <dir>]",
    "tsk backup add <git-url> [--every <when>] [--state-dir <dir>]",
    "tsk backup list [--state-dir <dir>]",
    "tsk backup remove <target> [--state-dir <dir>]",
];
pub(super) const RESTORE_USAGE: &[&str] = &["tsk restore [<version>] [--all] [--state-dir <dir>]"];
pub(super) const CAPTURE_USAGE: &[&str] = &["tsk capture [--home <name>] [--state-dir <dir>]"];

pub(super) fn lines(usage: &[&str]) -> Vec<String> {
    usage.iter().map(|line| (*line).to_string()).collect()
}

/// The option that every command for a board takes.
pub(super) const HOME_OPTION: (&str, &str) = (
    "--home <name>",
    "the Home it is for, on a machine with several; work:T12 is a task of the Home work",
);

/// What a command for a board refuses on a machine with several Homes.
pub(super) fn home_refusals() -> String {
    "with several Homes: home-required, unknown-home, ambiguous-home, other-home, home-mismatch, home-pinned, home-unreadable".into()
}

/// What `list` and `watch` refuse.
fn list_refusals() -> Vec<String> {
    vec![
        "unknown-task: a task address that is not on the board".into(),
        "unknown-project: a -p name shared by two or more projects".into(),
        "unknown-environment: an --env name no machine joined as".into(),
        home_refusals(),
    ]
}

pub(super) fn exit_line(success: &str, refusal: Option<&str>, store_io: bool) -> String {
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
        "usage: tsk [--home <name>]\n       tsk [capture] | <command> [args] | help [<command>] | --help | --version\n\n",
        "Tasks\n",
        "  add       create a task, or every task in a JSON plan\n",
        "  list      read tasks\n",
        "  watch     wait until matching tasks change\n",
        "  status    set a task's status, block it, or put it up for review\n",
        "  edit      change title, notes, assignee, base, due, after, or who it waits on\n",
        "  steps     add, toggle, rename, move, or remove a step\n",
        "  checks    mark a review check open, passed, or failed\n",
        "  artifacts attach URLs or file paths to a task\n",
        "  reply     answer a block, or give feedback on a review\n",
        "  dispatch  launch a task's assigned agent in its own worktree\n",
        "  approve   sign what an agent on another machine may do\n",
        "  clean     remove a dispatched task's worktree and merged branch\n\n",
        "Board\n",
        "  archive    hide a task from the working views\n",
        "  unarchive  put an archived task back\n",
        "  project    archive or unarchive a project\n",
        "  serve      serve the board to the devices you paired with it\n",
        "  join       pair this machine with a board served elsewhere\n",
        "  home       name, list, or forget the Homes this machine is paired with\n",
        "  runner     run agents on this machine for the board it joined\n",
        "  sync       send what a paired machine changed offline, and settle conflicts\n",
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
                        "a project on the board, or an absolute path; on a joined device also a relative one",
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
                        "--checkout worktree|branch",
                        "where its agent works: a worktree of its own, or a branch in the project folder",
                    ),
                    ("--clear-checkout", "leave that to config.toml"),
                    ("--env <name>", "run on this joined machine, by its name on the board"),
                    ("--clear-env", "run where the project does"),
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
                    HOME_OPTION,
                    ("--state-dir <dir>", "use another board store"),
                    ("--flag=<value>", "use = for a value that starts with -"),
                ],
            ),
            group(
                "Plan: a JSON array of objects, one per task",
                &[
                    ("title", "required"),
                    (
                        "notes, thread, assignee, base, due",
                        "strings, as for the flags",
                    ),
                    ("checkout", "worktree or branch"),
                    (
                        "project",
                        "a name or path; null is the desk",
                    ),
                    ("steps", "an array of strings, in order"),
                    ("status", "open or ready"),
                    (
                        "ref",
                        "a name for this item: letters, digits, - or _",
                    ),
                    (
                        "after",
                        "an array of task numbers, or \"@ref\" for another item",
                    ),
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
            "echo '[{\"title\":\"Fix\",\"ref\":\"a\"},{\"title\":\"Ship\",\"after\":[\"@a\"]}]' | tsk add".into(),
        ],
        refusals: vec![
            "empty-title, invalid-title, unknown-project, project-archived, unknown-base, unknown-environment, invalid-due, invalid-after, empty-step-text, invalid-step-text".into(),
            "in a plan item: invalid-item, invalid-ref, invalid-thread, invalid-assignee, invalid-after, invalid-due, empty-step-text, invalid-step-text".into(),
            home_refusals(),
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
                    (
                        "--all-homes",
                        "every Home of this machine, all of each unless -p or --desk says less; with --json one {home, result or error} for each",
                    ),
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
                    (
                        "--env <name>",
                        "only tasks that run on this joined machine, by its name on the board",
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
                    HOME_OPTION,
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
                        "with --json: leave out ids, nulls, empty lists, and a task in full's history and dispatch details",
                    ),
                    (
                        "--fields <keys>",
                        "with --json: keep only these keys, comma-separated; block.why keeps one key inside block, review, last_closed, or dispatch",
                    ),
                    (
                        "--include <parts>",
                        "with a task and --json: last-closed, history, history:<n>, past, dispatch, argv, ids",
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
            "tsk list --all-homes --needs-you".into(),
        ],
        refusals: list_refusals(),
        exit: exit_line(
            "tasks listed",
            Some("unknown task or environment, or a -p name matches more than one project"),
            true,
        ),
    })
}

/// Append usage within one terminal width, keeping syntax groups intact.
pub(super) fn append_usage_wrapped(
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

pub(super) fn append_help_wrapped(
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
                    "as tsk list: -p, --desk, --all, --thread, --no-thread, --assignee, --env, --open, --ready, --done, --archived, --status, --needs-you, --in-motion, --on, -q",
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
                    HOME_OPTION,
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
                        "with --json: keep only these row keys, or one inside block or review (block.why), and change",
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
        refusals: list_refusals(),
        exit: exit_line(
            "a change, the tasks already matching, or the timeout",
            Some("unknown task, or a -p name matches more than one project"),
            true,
        ),
    })
}

pub(super) const GUIDE_USAGE: &[&str] = &["tsk guide [worker | refine | dispatch]"];
