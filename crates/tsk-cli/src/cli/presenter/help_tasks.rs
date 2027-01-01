//! Help screens for task mutation commands.

use super::help::{
    exit_line, group, help, home_refusals, lines, HelpDoc, ARTIFACTS_USAGE, CHECKS_USAGE,
    CLEAN_USAGE, DISPATCH_USAGE, EDIT_USAGE, FOCUS_USAGE, HOME_OPTION, REPLY_USAGE, STATUS_USAGE,
    STEPS_USAGE,
};
use crate::cli::CliOutput;

pub fn steps_help() -> CliOutput {
    help(HelpDoc {
        usage: lines(STEPS_USAGE),
        purpose: "Add, toggle, rename, move, or remove one step on a task, or check or uncheck several.".into(),
        groups: vec![
            group(
                "Arguments",
                &[
                    ("<task>", "a task number, L- name or UUID"),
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
            group("Options", &[HOME_OPTION, ("--state-dir <dir>", "use another board store")]),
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
            "unknown-step, ambiguous-step, same-step".into(), home_refusals()],
        exit: exit_line(
            "step created, toggled, renamed, moved, or removed",
            Some("step refusal, verify with list before retrying"),
            true,
        ),
    })
}

pub fn artifacts_help() -> CliOutput {
    help(HelpDoc {
        usage: lines(ARTIFACTS_USAGE),
        purpose: "List, attach, or remove a task's artifacts: URLs and file paths. tsk stores the reference only; it never opens, copies, or checks the target.".into(),
        groups: vec![
            group(
                "Arguments",
                &[
                    ("<task>", "a task number, L- name or UUID"),
                    (
                        "<url|path>",
                        "an http:// or https:// URL, or an absolute file path",
                    ),
                    (
                        "<n>",
                        "the artifact's position, from 1, as tsk artifacts <task> prints it",
                    ),
                ],
            ),
            group(
                "Actions",
                &[
                    ("(none)", "list the task's artifacts"),
                    (
                        "add",
                        "attach a target, or give one already attached a new label",
                    ),
                    ("remove", "remove the artifact at that position"),
                ],
            ),
            group(
                "Options",
                &[
                    ("--label <text>", "with add: a short name for the target"),
                    HOME_OPTION,
                    ("--state-dir <dir>", "use another board store"),
                ],
            ),
            group(
                "Output",
                &[
                    ("--json", "print the list, or a receipt of the change, as JSON"),
                    ("--compact", "with --json: leave out null and empty fields"),
                ],
            ),
        ],
        examples: vec![
            "tsk artifacts T12".into(),
            "tsk artifacts T12 add https://example.com/pull/42 --label \"PR #42\"".into(),
            "tsk artifacts T12 add /tmp/screenshot.png".into(),
            "tsk artifacts T12 remove 2".into(),
        ],
        refusals: vec![
            "unknown-task, soft-deleted-task, unknown-artifact".into(),
            "invalid-artifact, artifact-too-long, empty-artifact-label, artifact-label-too-long"
                .into(), home_refusals()],
        exit: exit_line(
            "listed, attached, relabeled, already attached, or removed",
            Some("artifact refusal, nothing persisted"),
            true,
        ),
    })
}

pub fn checks_help() -> CliOutput {
    help(HelpDoc {
        usage: lines(CHECKS_USAGE),
        purpose: "Mark checks of a task's open review round.".into(),
        groups: vec![
            group(
                "Arguments",
                &[
                    ("<task>", "a task number, L- name or UUID"),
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
            "tsk checks T12 set 2 passed".into(),
            "tsk checks T12 set 1 failed".into(),
            "tsk checks T12 set 1=passed 2=passed 3=failed".into(),
        ],
        refusals: vec![
            "unknown-task, soft-deleted-task, not-in-review, unknown-check".into(),
            home_refusals(),
        ],
        exit: exit_line(
            "check set, or it already had that state",
            Some("check refusal, nothing persisted"),
            true,
        ),
    })
}

pub fn dispatch_help() -> CliOutput {
    help(HelpDoc {
        usage: lines(DISPATCH_USAGE),
        purpose: "Launch the task's assigned agent in its own worktree and a Herdr workspace, Rex tab, or pane, then set the task started.".into(),
        groups: vec![
            group("Arguments", &[("<task>", "a task number, L- name or UUID")]),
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
            group(
                "Configuration",
                &[
                    (
                        "[dispatch] worktrees",
                        "in config.toml; defaults to <state dir>/worktrees, layout <worktrees>/<repo>/<directory>",
                    ),
                    (
                        "[project.\"<path>\"] worktrees",
                        "overrides [dispatch] worktrees for one repository",
                    ),
                    (
                        "prompt, prompt_append",
                        "in [dispatch], [project.\"<path>\"], or [agent.<name>]; more specific prompt wins, appends stack",
                    ),
                    (
                        "placement",
                        "tab (default): a new Rex tab or Herdr workspace; split: a pane beside yours; minimized: a minimized pane in your Rex tab, in Herdr the same as tab. The first one set decides: [agent.<name>], [project.\"<path>\"], [dispatch]",
                    ),
                    (
                        "pull_request",
                        "in [dispatch] or [project.\"<path>\"]; auto (default): the default prompt asks for a pull request when the repository has a remote; off: commits only",
                    ),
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
            "no-assignee, assignee-not-agent, unknown-agent, agent-config".into(),
            "already-dispatched, other-host, no-host, needs-git-project".into(),
            "other-environment, ambiguous-environment".into(),
            "unknown-base, no-default-base, host-failed, unsafe-state-dir".into(),
            "Windows: unsupported-platform".into(),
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
            group("Arguments", &[("<task>", "a task number, L- name or UUID")]),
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
            "worktree-mismatch, other-host, host-failed, removal-timed-out, partly-removed".into(),
            "Windows: files-in-use, path-too-long".into(),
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

pub fn focus_help() -> CliOutput {
    help(HelpDoc {
        usage: lines(FOCUS_USAGE),
        purpose:
            "Go to the pane a dispatched task's agent runs in, in Herdr or Rex. Nothing on the task changes."
                .into(),
        groups: vec![
            group("Arguments", &[("<task>", "a task number, L- name or UUID")]),
            group(
                "Options",
                &[("--state-dir <dir>", "use another board store")],
            ),
            group(
                "Output",
                &[("--json", "print the result as one JSON object")],
            ),
        ],
        examples: vec!["tsk focus T12".into(), "tsk focus T12 --json".into()],
        refusals: vec![
            "unknown-task, soft-deleted-task, not-dispatched, already-cleaned".into(),
            "other-machine, other-host, no-host, agent-gone, agent-unconfirmed, host-failed".into(),
        ],
        exit: format!(
            "{} (code store-error)",
            exit_line("the agent's pane has the focus", Some("refused"), true)
        ),
    })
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
                        "a task number, L- name or UUID; several change as one set",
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
                    ("--artifact <url|path>", "attach a reference; repeat for more"),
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
                        "--artifact <url|path>",
                        "attach a reference to this round; repeat for more",
                    ),
                    (
                        "--on <who>",
                        "you (the default), an agent profile, or any other text",
                    ),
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
            "--artifact: invalid-artifact, artifact-too-long".into(),
            "several tasks, or --reply: would-dispatch; --reply: not-blocked, empty-reply".into(),
            "started: after-not-done, agent-gone, other-host, other-environment, ambiguous-environment, needs-git-project, unknown-agent, agent-config, unknown-base, no-default-base, host-failed, unsafe-state-dir, and on Windows unsupported-platform".into(),
            "done --clean: the clean codes except not-dispatched and already-cleaned".into(),
            "done --merge: the --clean codes, not-dispatched, already-cleaned, gh-unavailable, no-pr, pr-not-open, pr-base-mismatch, merge-failed, merge-config".into(), home_refusals()],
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
                    ("<task>", "a task number, L- name or UUID"),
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
            "tsk reply T12 \"Use postgres\"".into(),
            "tsk reply T12 \"Use postgres\" --send".into(),
            "tsk reply T12 -- \"-5 degrees is fine\"".into(),
        ],
        refusals: vec![
            "unknown-task, soft-deleted-task, not-blocked, empty-reply, text-too-long".into(), home_refusals()],
        exit: exit_line(
            "reply stored",
            Some("reply refusal, verify with list before retrying"),
            true,
        ),
    })
}

pub fn edit_help() -> CliOutput {
    help(HelpDoc {
        usage: lines(EDIT_USAGE),
        purpose: "Change a task's title, notes, assignee, thread, dispatch base, environment, due date, the tasks it runs after, or who its open block or review waits on. Scope stays as it is.".into(),
        groups: vec![
            group(
                "Arguments",
                &[(
                    "<task>...",
                    "a task number, L- name or UUID; several take --assignee, --unassign, --base, --clear-base, --env, --clear-env, --after, --clear-after, and --on, as one set",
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
                    ("--env <name>", "run on this joined machine, by its name on the board"),
                    ("--clear-env", "run where the project does"),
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
                    HOME_OPTION,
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
            "unknown-task, soft-deleted-task, empty-title, invalid-title, unknown-base, unknown-environment, invalid-due".into(),
            "active-dispatch: the task's dispatch is not cleaned up, so where it runs stays".into(),
            "--on: not-blocked (nothing open to change), invalid-blocker, text-too-long".into(),
            "invalid-after: the task itself, one not on the board, or one already done".into(),
            "after-loop: the link would close a loop".into(), home_refusals()],
        exit: exit_line(
            "fields written, or already had the values",
            Some("edit refusal, verify with list before retrying"),
            true,
        ),
    })
}
