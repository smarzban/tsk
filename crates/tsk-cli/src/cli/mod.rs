//! Process command-line routing and headless command execution.

use std::fs;
use std::io::{IsTerminal, Read};

use serde_json::Value;

use self::context::InvocationContext;
use crate::dispatch::{CleanupError, HostKind};

pub mod add;
pub mod approve;
pub mod archive;
mod args;
pub mod artifacts;
pub mod backup;
pub mod checks;
pub mod clean;
mod common;
pub mod context;
pub mod diff;
pub mod dispatch;
pub mod edit;
pub mod guide;
pub mod home;
pub mod join;
pub mod list;
pub mod parser;
pub mod presenter;
pub mod reply;
pub mod router;
pub mod runner;
pub mod serve;
pub mod status;
pub mod steps;
pub mod trash;
pub mod update;
pub mod watch;

/// Captured process output, used by the binary and headless integration tests.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CliOutput {
    pub stdout: String,
    pub stderr: String,
    pub code: u8,
}

/// Run a selected headless command. `stdin` is consumed only by plan-form `add`.
pub fn run_with<S, I, R>(args: I, stdin: R, stdin_is_tty: bool) -> CliOutput
where
    S: AsRef<str>,
    I: IntoIterator<Item = S>,
    R: Read,
{
    run_with_terminal_width(args, stdin, stdin_is_tty, None)
}

/// Run a headless command with the width of an attached output terminal.
/// `None` keeps redirected output on its stored logical lines.
pub fn run_with_terminal_width<S, I, R>(
    args: I,
    mut stdin: R,
    stdin_is_tty: bool,
    terminal_width: Option<usize>,
) -> CliOutput
where
    S: AsRef<str>,
    I: IntoIterator<Item = S>,
    R: Read,
{
    let args = help_alias(
        args.into_iter()
            .map(|argument| argument.as_ref().to_owned())
            .collect::<Vec<_>>(),
    );
    if let Some(output) = home::run::run(&args, &mut stdin, stdin_is_tty, terminal_width) {
        return output;
    }
    let context = InvocationContext::from_process();
    run_in(args, &mut stdin, stdin_is_tty, terminal_width, &context)
}

/// Run a command as `context` has it: by whom, from where, and on which board.
pub(crate) fn run_in<R: Read>(
    args: Vec<String>,
    stdin: &mut R,
    stdin_is_tty: bool,
    terminal_width: Option<usize>,
    context: &InvocationContext,
) -> CliOutput {
    let state_dir = args::scan_state_dir(&args);
    as_context(state_dir, context, || {
        run_verb(args, stdin, stdin_is_tty, terminal_width, context)
    })
}

/// Run `body` as `context` has it, with the settings of the machine whose board that is.
pub(crate) fn as_context<T>(
    state_dir: std::path::PathBuf,
    context: &InvocationContext,
    body: impl FnOnce() -> T,
) -> T {
    // Every change a verb makes is recorded as made by the context's actor.
    // Your handle reads as the store's `[board] me`, which typed names also accept. It is read
    // the first time a verb needs it, and every setting a verb reads shares one read of
    // `config.toml`.
    let state_dir = context.state_dir(Some(state_dir));
    let known = context.home().map(|home| home.board().owner.clone());
    crate::agents::with_config_cache(|| {
        crate::domain::with_owner_name_lazy(
            move || known.unwrap_or_else(|| owner_name(&state_dir)),
            || crate::domain::acting_as(&context.actor, body),
        )
    })
}

/// The line a person at a terminal gets after a board verb when an installed agent skill is
/// older than this tsk. Not in an agent's pane, which would use up the one time it shows, and
/// not beside output a script asked for.
pub fn outdated_skill_notice(args: &[String]) -> Option<String> {
    let for_a_script = args
        .iter()
        .skip(1)
        .any(|arg| arg == "--json" || arg.starts_with("--format"));
    if for_a_script || std::env::var_os(crate::domain::AGENT_ENV).is_some() {
        return None;
    }
    crate::setup_agent::outdated_skill_notice(&args::scan_state_dir(args))
}

/// `-h` is `--help` for `tsk` and every command. After `--` it stays literal text, so a reply
/// or step can still read `-h`.
pub fn help_alias(mut args: Vec<String>) -> Vec<String> {
    if args.get(1).map(String::as_str) == Some(router::NAME_AGENT_FLAG) {
        return args;
    }
    for arg in args.iter_mut().skip(1).take_while(|arg| *arg != "--") {
        if arg == "-h" {
            *arg = "--help".into();
        }
    }
    args
}

/// Whether a verb that opens the store is asking only for its help, read by that verb's own
/// parser so a `--help` that is a flag's value, or after `--`, is not one. Help needs no
/// store, so it needs no home either.
pub fn verb_help_requested(args: &[String]) -> bool {
    match args.get(1).map(String::as_str) {
        Some("add") => parser::parse_flag_add(args).is_ok_and(|input| input.help),
        Some("steps") => parser::parse_flag_steps(args).is_ok_and(|input| input.help),
        Some("checks") => parser::parse_flag_checks(args).is_ok_and(|input| input.help),
        Some("artifacts") => parser::parse_flag_artifacts(args).is_ok_and(|input| input.help),
        Some("list") => list::parse(args).is_ok_and(|input| input.help),
        Some("watch") => watch::parse(args).is_ok_and(|input| input.help),
        Some("status") => parser::parse_flag_status(args).is_ok_and(|input| input.help),
        Some("reply") => parser::parse_flag_reply(args).is_ok_and(|input| input.help),
        Some("dispatch") => parser::parse_flag_dispatch(args).is_ok_and(|input| input.help),
        Some("clean") => parser::parse_flag_clean(args).is_ok_and(|input| input.help),
        Some("diff") => parser::parse_flag_diff(args).is_ok_and(|input| input.help),
        Some("edit") => parser::parse_flag_edit(args).is_ok_and(|input| input.help),
        Some("trash") => parser::parse_flag_trash(args).is_ok_and(|input| input.help),
        Some("backup" | "restore") => backup::help_requested(args),
        Some(verb @ ("archive" | "unarchive")) => {
            parser::parse_flag_archive(args, verb).is_ok_and(|input| input.help)
        }
        Some("project") => parser::parse_flag_project(args).is_ok_and(|input| input.help),
        Some("serve") => serve::parse(args).is_ok_and(|input| input.help),
        Some("join") => join::parse(args).is_ok_and(|input| input.help),
        Some("home") => home::names::parse(args).is_ok_and(|input| input.help),
        Some("runner") => runner::parse(args).is_ok_and(|input| input.help),
        Some("approve") => approve::parse(args).is_ok_and(|input| input.help),
        Some("sync") => home::sync::parse(args).is_ok_and(|input| input.help),
        _ => false,
    }
}

/// `[board] me` from that store. Settings errors are the board's to show; here they only fall
/// back to `you`.
fn owner_name(state_dir: &std::path::Path) -> Option<String> {
    let config = crate::agents::ConfigDocument::read(state_dir);
    let profiles = config.agent_profiles().unwrap_or_default();
    config.owner_name(&profiles).name
}

fn run_verb<R: Read>(
    args: Vec<String>,
    mut stdin: &mut R,
    stdin_is_tty: bool,
    terminal_width: Option<usize>,
    context: &InvocationContext,
) -> CliOutput {
    match args.get(1).map(String::as_str) {
        Some("help") => run_help(args),
        Some("setup") => run_setup(args, &mut stdin, stdin_is_tty),
        Some("guide") => guide::run(args.get(2..).unwrap_or_default()),
        Some("capture") if args.get(2).map(String::as_str) == Some("--help") => {
            presenter::capture_help()
        }
        Some("update") if args.get(2).map(String::as_str) == Some("--help") => {
            presenter::update_help()
        }
        Some("add") => run_add(args, &mut stdin, stdin_is_tty, context),
        Some("steps") => run_steps(args, context),
        Some("checks") => run_checks(args, context),
        Some("artifacts") => run_artifacts(args, context),
        Some("list") => run_list(args, terminal_width, context),
        Some("watch") => run_watch(args, context),
        Some("status") => run_status(args, context),
        Some("reply") => run_reply(args, context),
        Some("dispatch") => run_dispatch(args, context),
        Some("clean") => run_clean(args, context),
        Some("diff") => run_diff(args, context),
        Some("edit") => run_edit(args, context),
        Some("trash") => run_trash(args, context),
        Some("backup") => backup::run_backup(args),
        Some("restore") => backup::run_restore(args, &mut stdin, stdin_is_tty),
        Some("project") => run_project(args, context),
        Some("serve") => run_serve(args, stdin_is_tty),
        Some("join") => run_join(args, &mut stdin, stdin_is_tty),
        Some("home") => run_home(args),
        Some("runner") => run_runner(args, &mut stdin, stdin_is_tty),
        Some("approve") => run_approve(args, &mut stdin, context),
        Some("sync") => run_sync(args),
        verb @ (Some("archive") | Some("unarchive")) => {
            let (verb, archive) = if verb == Some("archive") {
                ("archive", true)
            } else {
                ("unarchive", false)
            };
            run_archive(args, verb, archive, context)
        }
        _ => presenter::usage(
            "expected add, steps, checks, artifacts, list, watch, status, reply, dispatch, approve, clean, diff, edit, trash, backup, restore, archive, unarchive, project, serve, join, home, runner, or sync command",
        ),
    }
}

/// Verbs that may fetch a base's remote share the fetch window with later `tsk` processes.
fn share_fetch_window(state_dir: &Option<std::path::PathBuf>) {
    let dir = common::state_dir_or_default(state_dir.clone());
    crate::git_base::remember_fetches_in(&dir);
}

fn run_help(args: Vec<String>) -> CliOutput {
    match args.get(2..).unwrap_or(&[]) {
        [] => CliOutput {
            stdout: presenter::top_level_help(),
            stderr: String::new(),
            code: 0,
        },
        [flag] if flag == "--help" => CliOutput {
            stdout: presenter::top_level_help(),
            stderr: String::new(),
            code: 0,
        },
        [verb] => match verb.as_str() {
            "capture" => presenter::capture_help(),
            "add" => presenter::add_help(),
            "steps" => presenter::steps_help(),
            "checks" => presenter::checks_help(),
            "artifacts" => presenter::artifacts_help(),
            "list" => presenter::list_help(None),
            "watch" => presenter::watch_help(),
            "status" => presenter::status_help(),
            "reply" => presenter::reply_help(),
            "dispatch" => presenter::dispatch_help(),
            "clean" => presenter::clean_help(),
            "diff" => presenter::diff_help(),
            "edit" => presenter::edit_help(),
            "trash" => presenter::trash_help(),
            "backup" => presenter::backup_help(),
            "restore" => presenter::restore_help(),
            "archive" => presenter::archive_help("archive"),
            "unarchive" => presenter::archive_help("unarchive"),
            "project" => presenter::project_help(),
            "serve" => presenter::serve_help(),
            "join" => presenter::join_help(),
            "home" => presenter::home_help(),
            "runner" => presenter::runner_help(),
            "approve" => presenter::approve_help(),
            "sync" => presenter::sync_help(),
            "setup" => presenter::setup_help(),
            "update" => presenter::update_help(),
            "guide" => presenter::guide_help(),
            _ => presenter::help_usage(&format!("unknown command {verb}")),
        },
        _ => presenter::help_usage("expected at most one command"),
    }
}

fn run_steps(args: Vec<String>, context: &InvocationContext) -> CliOutput {
    let input = match parser::parse_flag_steps(&args) {
        Ok(input) => input,
        Err(reason) => return presenter::steps_usage(&reason),
    };
    if input.help {
        return presenter::steps_help();
    }
    if input.compact && !input.json {
        return presenter::steps_usage("--compact needs --json");
    }
    let (Some(task), Some(action)) = (input.task, input.action) else {
        return presenter::steps_usage("task id and action are required");
    };
    match steps::run(task, action, input.state_dir, context) {
        Ok(result) if input.json => presenter::steps_json(&result, input.compact),
        Ok(result) => presenter::steps(result),
        Err(error) => presenter::steps_rejected(error, task),
    }
}

fn run_checks(args: Vec<String>, context: &InvocationContext) -> CliOutput {
    let input = match parser::parse_flag_checks(&args) {
        Ok(input) => input,
        Err(reason) => return presenter::checks_usage(&reason),
    };
    if input.help {
        return presenter::checks_help();
    }
    if input.compact && !input.json {
        return presenter::checks_usage("--compact needs --json");
    }
    let (Some(task), Some(action)) = (input.task, input.action) else {
        return presenter::checks_usage("task id and action are required");
    };
    let many = matches!(action, checks::ChecksAction::SetMany(_));
    match checks::run(task, action, input.state_dir, context) {
        Ok(result) if many && input.json => presenter::checks_many_json(&result, input.compact),
        Ok(result) if many => presenter::checks_many(result),
        Ok(result) if input.json => presenter::checks_json(&result, input.compact),
        Ok(result) => presenter::checks(result),
        Err(error) => presenter::checks_rejected(error, task),
    }
}

fn run_artifacts(args: Vec<String>, context: &InvocationContext) -> CliOutput {
    let input = match parser::parse_flag_artifacts(&args) {
        Ok(input) => input,
        Err(reason) => return presenter::artifacts_usage(&reason),
    };
    if input.help {
        return presenter::artifacts_help();
    }
    if input.compact && !input.json {
        return presenter::artifacts_usage("--compact needs --json");
    }
    let (Some(task), Some(action)) = (input.task, input.action) else {
        return presenter::artifacts_usage("task id is required");
    };
    match artifacts::run(task, action, input.state_dir, context) {
        Ok(done) if input.json => presenter::artifacts_json(&done, input.compact),
        Ok(done) => presenter::artifacts(&done),
        Err(error) => presenter::artifacts_rejected(error, task),
    }
}

fn run_dispatch(args: Vec<String>, context: &InvocationContext) -> CliOutput {
    let input = match parser::parse_flag_dispatch(&args) {
        Ok(input) => input,
        Err(reason) => return presenter::dispatch_usage(&reason),
    };
    if input.help {
        return presenter::dispatch_help();
    }
    if input.compact && !input.json {
        return presenter::dispatch_usage("--compact needs --json");
    }
    if input.json && input.show_prompt {
        return presenter::dispatch_usage("--json cannot be used with --show-prompt");
    }
    let Some(task) = input.task else {
        return presenter::dispatch_usage("task number is required");
    };
    if input.show_prompt {
        return match dispatch::show_prompt(task, input.base.as_deref(), input.state_dir, context) {
            Ok(preview) => presenter::prompt_preview(preview),
            Err(error) => presenter::dispatch_rejected(error, task),
        };
    }
    share_fetch_window(&input.state_dir);
    match dispatch::run(task, input.again, input.base, input.state_dir, context) {
        Ok(result) if input.json => presenter::dispatched_json(result, input.compact),
        Ok(result) => presenter::dispatched(result),
        Err(error) => presenter::dispatch_rejected(error, task),
    }
}

fn run_diff(args: Vec<String>, context: &InvocationContext) -> CliOutput {
    let input = match parser::parse_flag_diff(&args) {
        Ok(input) => input,
        Err(reason) => return presenter::diff_usage(&reason),
    };
    if input.help {
        return presenter::diff_help();
    }
    let Some(task) = input.task else {
        return presenter::diff_usage("task number is required");
    };
    match diff::run(task, input.state_dir, context) {
        Ok(()) => CliOutput {
            stdout: String::new(),
            stderr: String::new(),
            code: 0,
        },
        Err(error) => presenter::diff_rejected(error, task),
    }
}

fn run_clean(args: Vec<String>, context: &InvocationContext) -> CliOutput {
    let input = match parser::parse_flag_clean(&args) {
        Ok(input) => input,
        Err(reason) => return presenter::clean_usage(&reason),
    };
    if input.help {
        return presenter::clean_help();
    }
    if input.compact && !input.json {
        return presenter::clean_usage("--compact needs --json");
    }
    let Some(task) = input.task else {
        return presenter::clean_usage("task number is required");
    };
    share_fetch_window(&input.state_dir);
    let output = if input.merge {
        let (state_dir, mut host) =
            dispatch::system_host(Some(context.state_dir(input.state_dir)), context);
        let host_kind = context.host_kind();
        merge_done_clean_with_host(
            task,
            state_dir,
            "clean",
            input.json,
            &context.actor,
            host_kind,
            &mut host,
        )
    } else {
        match clean::run(task, input.state_dir, context) {
            Ok(result) => presenter::cleaned(result, input.json),
            Err(error) => presenter::clean_rejected(error, task),
        }
    };
    if input.compact {
        presenter::compact_stdout(output)
    } else {
        output
    }
}

/// Both `--merge` forms: merge the task's pull request first, and only once GitHub shows it
/// merged set the task done, then clean its dispatch. A refusal before the merge changes
/// nothing. After it, a done-save failure (exit 3) or a cleanup refusal (exit 1) still
/// reports what merged, in `--json` too: the PR is merged whatever follows.
pub fn merge_done_clean_with_host(
    task: parser::TaskAddress,
    state_dir: std::path::PathBuf,
    verb: &str,
    json: bool,
    actor: &str,
    host_kind: HostKind,
    host: &mut impl crate::dispatch::DispatchHost,
) -> CliOutput {
    let merged = match clean::merge_with_host(task, Some(state_dir.clone()), host_kind, host) {
        Ok(merged) => merged,
        Err(refused) => return presenter::merge_rejected(verb, &refused),
    };
    let mut output = CliOutput {
        stdout: String::new(),
        stderr: String::new(),
        code: 0,
    };
    if !json {
        output.stdout.push_str(&presenter::merged(&merged));
    }
    let done = status::run_done_with_host(task, Some(state_dir.clone()), host_kind, actor, host);
    let (result, released) = match done {
        Ok(done) => done,
        Err(error) => {
            let code = error.code();
            let refused = presenter::status_rejected(error, task);
            let refused_stderr = refused
                .stderr
                .replacen("tsk status:", &format!("tsk {verb}:"), 1);
            if json {
                output.stdout =
                    presenter::merge_partial_json(&merged, false, "done", code, &refused_stderr);
            }
            output.stderr.push_str(&refused_stderr);
            output.code = refused.code;
            return output;
        }
    };
    status::name_released(&released);
    let lines = if json {
        &mut output.stderr
    } else {
        &mut output.stdout
    };
    if !json {
        lines.push_str(&presenter::status(result).stdout);
    }
    if let Some(line) = crate::dispatch::released_message(&released) {
        lines.push_str(&crate::text::terminal_text(&line));
        lines.push('\n');
    }
    // The done and the start are durable: a lost record or rollback is a warning.
    for warning in crate::dispatch::released_warnings(&released) {
        output.stderr.push_str(&crate::text::terminal_text(&format!(
            "tsk {verb}: warning: {warning}"
        )));
        output.stderr.push('\n');
    }
    share_fetch_window(&Some(state_dir.clone()));
    match clean::run_with_host(task, Some(state_dir), host_kind, host) {
        Ok(result) => output
            .stdout
            .push_str(&presenter::cleaned_merged(result, Some(&merged), json).stdout),
        Err(error) => {
            let code = error.code();
            let refused = presenter::clean_rejected(error, task);
            let refused_stderr = refused
                .stderr
                .replacen("tsk clean:", &format!("tsk {verb}:"), 1);
            if json {
                output.stdout =
                    presenter::merge_partial_json(&merged, true, "cleanup", code, &refused_stderr);
            }
            output.stderr.push_str(&refused_stderr);
            output.code = refused.code;
        }
    }
    output
}

fn run_status(args: Vec<String>, context: &InvocationContext) -> CliOutput {
    let input = match parser::parse_flag_status(&args) {
        Ok(input) => input,
        Err(reason) => return presenter::status_usage(&reason),
    };
    if input.help {
        return presenter::status_help();
    }
    if input.compact && !input.json {
        return presenter::status_usage("--compact needs --json");
    }
    let (Some(task), Some(status)) = (input.task, input.status) else {
        return presenter::status_usage(if input.task.is_none() {
            "task number is required"
        } else {
            "status is required"
        });
    };
    let (json, compact) = (input.json, input.compact);
    let flags = status::StartFlags {
        again: input.again,
        no_dispatch: input.no_dispatch,
        force: input.force,
    };
    if !input.more.is_empty() {
        // A done may release and launch what waited on the set.
        share_fetch_window(&input.state_dir);
        let targets: Vec<parser::TaskAddress> = std::iter::once(task).chain(input.more).collect();
        return match status::run_many(&targets, status, flags, input.state_dir, context) {
            Ok(many) if json => presenter::status_many_json(many, compact),
            Ok(many) => presenter::status_many(many),
            Err((error, task)) => presenter::status_rejected(error, task),
        };
    }
    if let Some(text) = input.reply {
        return match status::run_started_reply(
            task,
            flags,
            &text,
            input.send,
            input.state_dir,
            context,
        ) {
            Ok((result, reply)) => presenter::status_replied(&result, reply, json, compact),
            Err(error) => presenter::status_rejected(error, task),
        };
    }
    let receipt = |result: &status::StatusResult, extras: presenter::StatusExtras| {
        presenter::status_json(result, extras, compact)
    };
    // A start may launch the assigned agent (`--again` and `--no-dispatch` only reach here).
    if status == crate::domain::HumanStatus::Started {
        share_fetch_window(&input.state_dir);
        return match status::run_started(task, flags, input.state_dir, context) {
            Ok(status::StartOutcome::Status(result)) if json => {
                receipt(&result, presenter::StatusExtras::default())
            }
            Ok(status::StartOutcome::Status(result)) => presenter::status(result),
            Ok(status::StartOutcome::NoLaunch(result, reason)) if json => receipt(
                &result,
                presenter::StatusExtras {
                    no_launch: Some(reason.to_string()),
                    ..Default::default()
                },
            ),
            Ok(status::StartOutcome::NoLaunch(result, reason)) => {
                let mut output = presenter::status(result);
                output.stdout.push_str(&format!("no launch: {reason}\n"));
                output
            }
            Ok(status::StartOutcome::Dispatched(result, dispatched)) if json => {
                let mut output = receipt(
                    &result,
                    presenter::StatusExtras {
                        dispatch: Some(presenter::dispatch_receipt(&dispatched)),
                        ..Default::default()
                    },
                );
                if let Some(warning) = dispatched.warning {
                    output.stderr = format!(
                        "tsk status: warning: {}\n",
                        crate::text::terminal_text(&warning)
                    );
                }
                output
            }
            Ok(status::StartOutcome::Dispatched(result, dispatched)) => {
                presenter::status_dispatched(result, *dispatched)
            }
            Ok(status::StartOutcome::Delivered(result, line)) if json => receipt(
                &result,
                presenter::StatusExtras {
                    delivered: Some(line),
                    ..Default::default()
                },
            ),
            Ok(status::StartOutcome::Delivered(result, line)) => {
                let mut output = presenter::status(result);
                output.stdout.push_str(&crate::text::terminal_text(&line));
                output.stdout.push('\n');
                output
            }
            Err(error) => presenter::status_rejected(error, task),
        };
    }
    if input.merge {
        share_fetch_window(&input.state_dir);
        let (state_dir, mut host) =
            dispatch::system_host(Some(context.state_dir(input.state_dir)), context);
        let host_kind = context.host_kind();
        // With `--json` the receipt is the one `tsk clean --merge --json` prints.
        let output = merge_done_clean_with_host(
            task,
            state_dir,
            "status",
            json,
            &context.actor,
            host_kind,
            &mut host,
        );
        return if compact {
            presenter::compact_stdout(output)
        } else {
            output
        };
    }
    let state_dir = input.state_dir.clone();
    let outcome = if status == crate::domain::HumanStatus::Done {
        share_fetch_window(&input.state_dir);
        status::run_done(task, input.state_dir, context)
    } else if status == crate::domain::HumanStatus::Ready {
        // Leaving a block for ready sends its replies to the running agent.
        return match status::run_ready(task, input.state_dir, context) {
            Ok((result, line)) if json => receipt(
                &result,
                presenter::StatusExtras {
                    delivered: line,
                    ..Default::default()
                },
            ),
            Ok((result, line)) => {
                let mut output = presenter::status(result);
                if let Some(line) = line {
                    output.stdout.push_str(&crate::text::terminal_text(&line));
                    output.stdout.push('\n');
                }
                output
            }
            Err(error) => presenter::status_rejected(error, task),
        };
    } else {
        status::run(task, status, input.block, input.state_dir, context)
            .map(|result| (result, Vec::new()))
    };
    match outcome {
        Ok((result, released)) => {
            let mut extras = presenter::StatusExtras {
                released: released.iter().map(|released| released.number).collect(),
                ..Default::default()
            };
            let mut output = if json {
                CliOutput {
                    stdout: String::new(),
                    stderr: String::new(),
                    code: 0,
                }
            } else {
                presenter::status(result.clone())
            };
            if !json {
                if let Some(line) = crate::dispatch::released_message(&released) {
                    output.stdout.push_str(&crate::text::terminal_text(&line));
                    output.stdout.push('\n');
                }
            }
            // The done and the start are durable: a lost record or rollback is a warning.
            for warning in crate::dispatch::released_warnings(&released) {
                output.stderr.push_str(&crate::text::terminal_text(&format!(
                    "tsk status: warning: {warning}"
                )));
                output.stderr.push('\n');
            }
            if input.clean {
                share_fetch_window(&state_dir);
                match clean::run(task, state_dir, context) {
                    Ok(cleaned) if json => {
                        let cleaned = presenter::cleaned(cleaned, true).stdout;
                        extras.clean = serde_json::from_str(&cleaned).ok();
                    }
                    Ok(cleaned) => output
                        .stdout
                        .push_str(&presenter::cleaned(cleaned, false).stdout),
                    // `--clean` means clean what is there: no live dispatch is success.
                    Err(CleanupError::NotDispatched | CleanupError::AlreadyCleaned) if json => {
                        extras.clean = Some(Value::Null);
                    }
                    Err(CleanupError::NotDispatched | CleanupError::AlreadyCleaned) => {
                        output.stdout.push_str("nothing to clean\n")
                    }
                    Err(error) => {
                        let refused = presenter::clean_rejected(error, task);
                        let refused_stderr =
                            refused.stderr.replacen("tsk clean:", "tsk status:", 1);
                        output.stderr.push_str(&refused_stderr);
                        output.code = refused.code;
                    }
                }
            }
            if json {
                let stderr = std::mem::take(&mut output.stderr);
                let code = output.code;
                output = receipt(&result, extras);
                output.stderr = stderr;
                output.code = code;
            }
            output
        }
        Err(error) => presenter::status_rejected(error, task),
    }
}

fn run_reply(args: Vec<String>, context: &InvocationContext) -> CliOutput {
    let input = match parser::parse_flag_reply(&args) {
        Ok(input) => input,
        Err(reason) => return presenter::reply_usage(&reason),
    };
    if input.help {
        return presenter::reply_help();
    }
    if input.compact && !input.json {
        return presenter::reply_usage("--compact needs --json");
    }
    let (Some(task), Some(text)) = (input.task, input.text) else {
        return presenter::reply_usage(if input.task.is_none() {
            "task number is required"
        } else {
            "reply text is required"
        });
    };
    if input.send {
        return match reply::run_send(task, &text, input.state_dir, context) {
            Ok((result, outcome)) if input.json => {
                presenter::replied_json(&result, Some(&outcome), input.compact)
            }
            Ok((result, outcome)) => presenter::replied_and_sent(result, &outcome),
            Err(error) => presenter::reply_rejected(error, task),
        };
    }
    match reply::run(task, &text, input.state_dir, context) {
        Ok(result) if input.json => presenter::replied_json(&result, None, input.compact),
        Ok(result) => presenter::replied(result),
        Err(error) => presenter::reply_rejected(error, task),
    }
}

fn run_edit(args: Vec<String>, context: &InvocationContext) -> CliOutput {
    let input = match parser::parse_flag_edit(&args) {
        Ok(input) => parser::FlagEdit {
            on: input.on.map(|on| context.own_task(&on).to_string()),
            ..input
        },
        Err(reason) => return presenter::edit_usage(&reason),
    };
    if input.help {
        return presenter::edit_help();
    }
    if input.compact && !input.json {
        return presenter::edit_usage("--compact needs --json");
    }
    let Some(task) = input.task else {
        return presenter::edit_usage("task number is required");
    };
    let updated: Vec<&str> = [
        ("title", input.title.is_some()),
        (
            "notes",
            input.notes.is_some() || input.append_notes.is_some(),
        ),
        ("assignee", input.assignee.is_some() || input.unassign),
        ("thread", input.thread.is_some() || input.clear_thread),
        ("base", input.base.is_some() || input.clear_base),
        ("env", input.env.is_some() || input.clear_env),
        ("due", input.due.is_some() || input.clear_due),
        ("after", !input.after.is_empty() || input.clear_after),
        ("on", input.on.is_some()),
    ]
    .into_iter()
    .filter_map(|(field, set)| set.then_some(field))
    .collect();
    let (json, compact) = (input.json, input.compact);
    if input.title.is_none()
        && input.notes.is_none()
        && input.append_notes.is_none()
        && input.assignee.is_none()
        && !input.unassign
        && input.thread.is_none()
        && !input.clear_thread
        && input.base.is_none()
        && !input.clear_base
        && input.env.is_none()
        && !input.clear_env
        && input.due.is_none()
        && !input.clear_due
        && input.after.is_empty()
        && !input.clear_after
        && input.on.is_none()
    {
        return presenter::edit_usage(
            "title, notes, append-notes, assignee, thread, base, env, due, after, on, --unassign, --clear-thread, --clear-base, --clear-env, --clear-due, or --clear-after is required",
        );
    }
    let assignee = if input.unassign {
        Some(None)
    } else {
        input.assignee.map(Some)
    };
    let thread = if input.clear_thread {
        Some(None)
    } else {
        input.thread.map(Some)
    };
    let base = if input.clear_base {
        Some(None)
    } else {
        input.base.map(Some)
    };
    let env = if input.clear_env {
        Some(None)
    } else {
        input.env.map(Some)
    };
    let due = if input.clear_due {
        Some(None)
    } else {
        input.due.map(Some)
    };
    if matches!(base, Some(Some(_))) {
        share_fetch_window(&input.state_dir);
    }
    if !input.more.is_empty() {
        let targets: Vec<parser::TaskAddress> = std::iter::once(task).chain(input.more).collect();
        let fields = edit::EditFields {
            title: None,
            notes: None,
            append_notes: None,
            assignee,
            thread: None,
            base,
            env,
            due: None,
            after: if input.clear_after {
                Some(Vec::new())
            } else {
                (!input.after.is_empty()).then_some(input.after)
            },
            on: input.on,
        };
        return match edit::run_many(&targets, fields, input.state_dir, context) {
            Ok(results) if json => presenter::edited_many_json(&results, &updated, compact),
            Ok(results) => presenter::edited_many(results),
            Err((error, task)) => presenter::edit_rejected(error, task),
        };
    }
    match edit::run(
        task,
        edit::EditFields {
            title: input.title,
            notes: input.notes,
            append_notes: input.append_notes,
            assignee,
            thread,
            base,
            env,
            due,
            after: if input.clear_after {
                Some(Vec::new())
            } else {
                (!input.after.is_empty()).then_some(input.after)
            },
            on: input.on,
        },
        input.state_dir,
        context,
    ) {
        Ok(result) if json => presenter::edited_json(&result, &updated, compact),
        Ok(result) => presenter::edited(result),
        Err(error) => presenter::edit_rejected(error, task),
    }
}

fn run_archive(
    args: Vec<String>,
    verb: &'static str,
    archive: bool,
    context: &InvocationContext,
) -> CliOutput {
    let input = match parser::parse_flag_archive(&args, verb) {
        Ok(input) => input,
        Err(reason) => return presenter::archive_usage(verb, &reason),
    };
    if input.help {
        return presenter::archive_help(verb);
    }
    if input.compact && !input.json {
        return presenter::archive_usage(verb, "--compact needs --json");
    }
    let Some(task) = input.task else {
        return presenter::archive_usage(verb, "task number is required");
    };
    if !input.more.is_empty() {
        let targets: Vec<parser::TaskAddress> = std::iter::once(task).chain(input.more).collect();
        return match archive::run_tasks(&targets, archive, input.state_dir, context) {
            Ok(results) if input.json => presenter::archived_many_json(&results, input.compact),
            Ok(results) => presenter::archived_many(results, verb),
            Err(error) => presenter::archive_rejected(error, verb),
        };
    }
    match archive::run_task(task, archive, input.state_dir, context) {
        Ok(result) if input.json => presenter::archived_json(&result, input.compact),
        Ok(result) => presenter::archived(result, verb),
        Err(error) => presenter::archive_rejected(error, verb),
    }
}

fn run_project(args: Vec<String>, context: &InvocationContext) -> CliOutput {
    let input = match parser::parse_flag_project(&args) {
        Ok(input) => input,
        Err(reason) => return presenter::project_usage(&reason),
    };
    if input.help {
        return presenter::project_help();
    }
    let Some(action) = input.action else {
        return presenter::project_usage("project action is required");
    };
    let (verb, name, archive) = match action {
        parser::ProjectAction::Archive { name } => ("archive", name, true),
        parser::ProjectAction::Unarchive { name } => ("unarchive", name, false),
        parser::ProjectAction::Title { name, title } => {
            return match archive::run_project_title(name, title, input.state_dir, context) {
                Ok(result) => presenter::project_titled(result),
                Err(error) => presenter::project_title_rejected(error),
            };
        }
        parser::ProjectAction::Link { name, path } => {
            let path = path.as_deref();
            return match archive::link_project(&name, path, input.state_dir, context) {
                Ok(result) => presenter::project_linked(&result),
                Err(error) => presenter::project_checkout_rejected(&error),
            };
        }
        parser::ProjectAction::Add { title, path } => {
            let path = path.as_deref();
            return match archive::add_project(&title, path, input.state_dir, context) {
                Ok(result) => presenter::project_added(&result),
                Err(error) => presenter::project_checkout_rejected(&error),
            };
        }
    };
    match archive::run_project(name, archive, input.state_dir, context) {
        Ok(result) => presenter::project_archived(result, verb),
        Err(error) => presenter::archive_rejected(error, verb),
    }
}

fn run_serve(args: Vec<String>, stdin_is_tty: bool) -> CliOutput {
    let input = match serve::parse(&args) {
        Ok(input) => input,
        Err(reason) => return presenter::serve_usage(&reason),
    };
    if input.help {
        return presenter::serve_help();
    }
    if input.compact && !input.json {
        return presenter::serve_usage("--compact needs --json");
    }
    let Some(action) = input.action else {
        return presenter::serve_usage("serve action is required");
    };
    let done = serve::own_board(input.state_dir).and_then(|state_dir| match action {
        // These two talk on this process's own streams while they run.
        serve::ServeAction::Tailscale { https, port } => {
            serve::over_tailscale(&state_dir, https, port).map(|()| presenter::quiet())
        }
        serve::ServeAction::Stdio => serve::over_stdio(&state_dir).map(|()| presenter::quiet()),
        serve::ServeAction::Pair { name, role } => {
            serve::pair(&state_dir, &name, role, stdin_is_tty)
                .map(|pairing| presenter::pairing_opened(&pairing))
        }
        serve::ServeAction::PairRunner { name } => {
            serve::pair_runner(&state_dir, &name, stdin_is_tty)
                .map(|pairing| presenter::pairing_opened(&pairing))
        }
        serve::ServeAction::RevokeRunner { name } => {
            serve::revoke_runner(&state_dir, &name).map(|()| presenter::runner_revoked(&name))
        }
        serve::ServeAction::Devices => serve::devices(&state_dir)
            .map(|devices| presenter::devices_listed(&devices, input.json, input.compact)),
        serve::ServeAction::Revoke { name } => serve::revoke(&state_dir, &name)
            .map(|revoked| presenter::device_revoked(&name, &revoked)),
    });
    done.unwrap_or_else(|error| presenter::home_rejected("serve", &error))
}

fn run_approve<R: Read>(
    args: Vec<String>,
    stdin: &mut R,
    context: &InvocationContext,
) -> CliOutput {
    let input = match approve::parse(&args) {
        Ok(input) => input,
        Err(reason) => return presenter::approve_usage(&reason),
    };
    if input.help {
        return presenter::approve_help();
    }
    let done = match input.task {
        None => approve::key(input.state_dir, context).map(|key| presenter::owner_key(&key)),
        Some(task) => {
            share_fetch_window(&input.state_dir);
            let confirm = input.confirm.as_deref();
            let dir = input.state_dir;
            let done = approve::run(task, &input.what, dir, context, confirm, stdin);
            done.map(|approved| {
                status::name_released(&approved.released);
                presenter::approved(&approved)
            })
        }
    };
    done.unwrap_or_else(|error| presenter::approve_rejected(&error))
}

fn run_runner<R: Read>(args: Vec<String>, stdin: &mut R, stdin_is_tty: bool) -> CliOutput {
    use runner::RunnerAction;
    let input = match runner::parse(&args) {
        Ok(input) => input,
        Err(reason) => return presenter::runner_usage(&reason),
    };
    if input.help {
        return presenter::runner_help();
    }
    let Some(action) = input.action else {
        return presenter::runner_usage("runner action is required");
    };
    let state_dir = runner::state_dir(input.state_dir);
    if let Err(error) = runner::check_one_home(&state_dir) {
        return presenter::home_rejected("runner", &error);
    }
    let done = match action {
        RunnerAction::Enroll => runner::enroll(&state_dir, stdin, stdin_is_tty).and_then(|home| {
            Ok(presenter::runner_enrolled(
                &home,
                &runner::status(&state_dir)?,
            ))
        }),
        RunnerAction::Trust { key, remove } => runner::trust(&state_dir, key.clone(), remove)
            .map(|changed| presenter::runner_trusts(&key, remove, changed)),
        RunnerAction::Project {
            project,
            remove: true,
            ..
        } => runner::forget(&state_dir, &project).map(|()| presenter::runner_forgot(&project)),
        RunnerAction::Project { project, path, .. } => {
            runner::place(&state_dir, &project, path.as_deref())
                .map(|placed| presenter::runner_placed(&placed))
        }
        RunnerAction::Status => runner::status(&state_dir)
            .map(|standing| presenter::runner_standing(&standing, input.json, input.compact)),
        RunnerAction::Start { host } => {
            runner::start(&state_dir, host, stdin_is_tty).map(|()| presenter::quiet())
        }
    };
    done.unwrap_or_else(|error| presenter::home_rejected("runner", &error))
}

fn run_join<R: Read>(args: Vec<String>, stdin: &mut R, stdin_is_tty: bool) -> CliOutput {
    let input = match join::parse(&args) {
        Ok(input) => input,
        Err(reason) => return presenter::join_usage(&reason),
    };
    if input.help {
        return presenter::join_help();
    }
    let Some(route) = input.route else {
        return presenter::join_usage("a Home is required");
    };
    let name = input.home;
    match join::run(
        &route,
        name,
        input.replace,
        input.state_dir,
        stdin,
        stdin_is_tty,
    ) {
        Ok(joined) => presenter::joined(&joined),
        Err(error) => presenter::home_rejected("join", &error),
    }
}

fn run_home(args: Vec<String>) -> CliOutput {
    let input = match home::names::parse(&args) {
        Ok(input) => input,
        Err(reason) => return presenter::home_usage(&reason),
    };
    if input.help {
        return presenter::home_help();
    }
    let Some(action) = input.action else {
        return presenter::home_usage("home action is required");
    };
    match home::names::run(action, input.state_dir) {
        Ok(done) => presenter::home_done(&done, input.json, input.compact),
        Err(error) => presenter::home_rejected("home", &error),
    }
}

fn run_sync(args: Vec<String>) -> CliOutput {
    let input = match home::sync::parse(&args) {
        Ok(input) => input,
        Err(reason) => return presenter::sync_usage(&reason),
    };
    if input.help {
        return presenter::sync_help();
    }
    home::sync::run(&input)
}

fn run_list(
    args: Vec<String>,
    terminal_width: Option<usize>,
    context: &InvocationContext,
) -> CliOutput {
    let input = match list::parse(&args) {
        Ok(input) => input,
        Err(reason) => return presenter::list_usage(&reason, terminal_width),
    };
    if input.help {
        return presenter::list_help(terminal_width);
    }
    let output = input.output.clone();
    match list::run(input, context) {
        Ok(results) => presenter::list(results, &output, terminal_width),
        Err(error) => presenter::list_rejected(error, terminal_width),
    }
}

fn run_watch(args: Vec<String>, context: &InvocationContext) -> CliOutput {
    let input = match watch::parse(&args) {
        Ok(input) => input,
        Err(reason) => return presenter::watch_usage(&reason),
    };
    if input.help {
        return presenter::watch_help();
    }
    let output = input.list.output.clone();
    let watched = watch::Watcher::start(input, context);
    let event = watched.and_then(|watch| match context.home_session() {
        Some(home) => watch.wait_at(&home, context),
        None => watch.wait(),
    });
    match event {
        Ok(event) => presenter::watch_event(&event, &output),
        Err(error) => presenter::watch_rejected(error),
    }
}

fn run_trash(args: Vec<String>, context: &InvocationContext) -> CliOutput {
    let input = match parser::parse_flag_trash(&args) {
        Ok(input) => input,
        Err(reason) => return presenter::trash_usage(&reason),
    };
    if input.help {
        return presenter::trash_help();
    }
    let Some(action) = input.action else {
        return presenter::trash_usage("trash action is required");
    };
    match action {
        parser::TrashAction::Restore { target } => {
            match trash::run_restore(target, input.state_dir, context) {
                Ok(result) => presenter::trash_restored(result),
                Err(error) => presenter::trash_rejected(error),
            }
        }
    }
}

fn run_add<R: Read>(
    args: Vec<String>,
    stdin: &mut R,
    stdin_is_tty: bool,
    context: &InvocationContext,
) -> CliOutput {
    let input = match parser::parse_flag_add(&args) {
        Ok(input) => input,
        Err(reason) => return presenter::usage(&reason),
    };

    if input.help {
        return presenter::add_help();
    }
    if input.compact && !input.json {
        return presenter::usage("--compact needs --json");
    }
    let compact = input.compact;
    let output = add_output(input, stdin, stdin_is_tty, context);
    if compact {
        presenter::compact_stdout(output)
    } else {
        output
    }
}

fn add_output<R: Read>(
    input: parser::FlagAdd,
    stdin: &mut R,
    stdin_is_tty: bool,
    context: &InvocationContext,
) -> CliOutput {
    share_fetch_window(&input.state_dir);
    let values = match read_plan(&input, stdin, stdin_is_tty) {
        Ok(Some((_, values))) => values,
        Ok(None) => {
            let json = input.json;
            return match add::run(input, context) {
                Ok(result) => presenter::added(result, json),
                Err(error) => presenter::rejected(error),
            };
        }
        Err(reason) => return presenter::usage(&reason),
    };
    match add::run_plan(values, input.state_dir, context) {
        Ok(result) => presenter::plan(result),
        Err(error) => presenter::rejected(error),
    }
}

/// The JSON plan of `tsk add`, as it was typed and as its items. `None` for one task that the flags
/// name. The error is what is wrong with the command, whatever board it is for.
fn read_plan<R: Read + ?Sized>(
    input: &parser::FlagAdd,
    stdin: &mut R,
    stdin_is_tty: bool,
) -> Result<Option<(String, Vec<Value>)>, String> {
    const NOTHING_TO_ADD: &str = "title is required: use -t <title>, or pipe a JSON plan";
    if input.has_item_flags {
        return match input.title {
            Some(_) => Ok(None),
            None => Err("title is required".into()),
        };
    }
    if input.file.is_none() && stdin_is_tty {
        return Err(NOTHING_TO_ADD.into());
    }
    let source = read_plan_source(input, stdin)?;
    // Nobody piped a plan: `tsk add --json` without its title, in a harness that closes stdin.
    if input.file.is_none() && source.trim_start_matches('\u{feff}').trim().is_empty() {
        return Err(NOTHING_TO_ADD.into());
    }
    let items = parse_plan(&source)?;
    Ok(Some((source, items)))
}

fn read_plan_source<R: Read + ?Sized>(
    input: &parser::FlagAdd,
    stdin: &mut R,
) -> Result<String, String> {
    match input.file.as_deref() {
        Some(path) if path == std::path::Path::new("-") => {
            let mut source = String::new();
            stdin
                .read_to_string(&mut source)
                .map_err(|error| format!("could not read plan stdin: {error}"))?;
            Ok(source)
        }
        Some(path) => fs::read_to_string(path)
            .map_err(|error| format!("could not read plan file {}: {error}", path.display())),
        None => {
            let mut source = String::new();
            stdin
                .read_to_string(&mut source)
                .map_err(|error| format!("could not read plan stdin: {error}"))?;
            Ok(source)
        }
    }
}

fn parse_plan(source: &str) -> Result<Vec<Value>, String> {
    // Windows PowerShell 5.1 writes UTF-8 files with a byte order mark.
    let source = source.strip_prefix('\u{feff}').unwrap_or(source);
    let value: Value =
        serde_json::from_str(source).map_err(|error| format!("invalid JSON plan: {error}"))?;
    value
        .as_array()
        .cloned()
        .ok_or_else(|| "JSON plan must be an array".into())
}

fn run_setup<R: Read>(args: Vec<String>, stdin: &mut R, stdin_is_tty: bool) -> CliOutput {
    let interactive = stdin_is_tty && std::io::stderr().is_terminal();
    match crate::setup_agent::parse_bare(&args, interactive) {
        Err(error) => presenter::setup_error(&error.to_string(), 2),
        Ok(crate::setup_agent::Command::Help) => presenter::setup_help(),
        Ok(crate::setup_agent::Command::List { json }) => presenter::setup_agent_listed(json),
        Ok(crate::setup_agent::Command::DetectedIds) => match crate::setup_agent::detected_ids() {
            Ok(ids) => presenter::setup_agent_detected_ids(ids),
            Err(error) => presenter::setup_error(&error.to_string(), 1),
        },
        Ok(crate::setup_agent::Command::SkillStates) => {
            match crate::setup_agent::skill_states_text() {
                Ok(text) => presenter::setup_probe(text),
                Err(error) => presenter::setup_error(&error.to_string(), 1),
            }
        }
        Ok(crate::setup_agent::Command::HerdrCheck) => match crate::setup::herdr_setup_present() {
            Ok(true) => presenter::setup_probe("bound\n".to_string()),
            Ok(false) => presenter::setup_probe("unbound\n".to_string()),
            Err(error) => presenter::setup_herdr_error(&error.to_string(), 1),
        },
        Ok(crate::setup_agent::Command::RexCheck) => match crate::setup::rex::rex_setup_present() {
            Ok(true) => presenter::setup_probe("bound\n".to_string()),
            Ok(false) => presenter::setup_probe("unbound\n".to_string()),
            Err(error) => presenter::setup_herdr_error(&error.to_string(), 1),
        },
        Ok(crate::setup_agent::Command::Rex(options)) => {
            let mut reader = std::io::BufReader::new(stdin);
            let mut stderr = std::io::stderr();
            match crate::setup::rex::run(&options, &mut reader, &mut stderr, interactive) {
                Ok(result) => presenter::setup_rex(result),
                Err(error) => presenter::setup_herdr_error(&error.to_string(), 1),
            }
        }
        Ok(crate::setup_agent::Command::Interactive { json }) => {
            let mut reader = std::io::BufReader::new(stdin);
            let mut stderr = std::io::stderr();
            match crate::setup_agent::run_interactive_batch(&mut reader, &mut stderr, interactive) {
                Ok(result) => presenter::setup_agent_batch(result, json, false),
                Err(crate::setup_agent::Error::Usage(reason)) => presenter::setup_error(&reason, 2),
                Err(error) => presenter::setup_error(&error.to_string(), 1),
            }
        }
        Ok(crate::setup_agent::Command::AgentsYes {
            json,
            force,
            select,
        }) => {
            let selection = crate::setup_agent::Selection::or_default(select);
            match crate::setup_agent::install_detected(force, selection) {
                Ok(result) => {
                    let hint = select.is_none()
                        && result
                            .applied
                            .iter()
                            .any(|(_, outcome)| outcome.lacks_coordinator());
                    presenter::setup_agent_batch(result, json, hint)
                }
                Err(crate::setup_agent::Error::Usage(reason)) => presenter::setup_error(&reason, 2),
                Err(error) => presenter::setup_error(&error.to_string(), 1),
            }
        }
        Ok(crate::setup_agent::Command::Herdr) => {
            let mut reader = std::io::BufReader::new(stdin);
            let mut stderr = std::io::stderr();
            match crate::setup::run(&mut reader, &mut stderr, interactive) {
                Ok(result) => presenter::setup(result),
                Err(error) => presenter::setup_herdr_error(&error.to_string(), 1),
            }
        }
        Ok(crate::setup_agent::Command::Skill {
            target,
            force,
            json,
            select,
        }) => match crate::setup_agent::install(
            &target,
            force,
            crate::setup_agent::Selection::or_default(select),
        ) {
            Ok(outcome) => {
                let hint = select.is_none() && outcome.lacks_coordinator();
                presenter::setup_agent_written(&target, &outcome, json, hint)
            }
            Err(crate::setup_agent::Error::Exists(path)) => {
                presenter::setup_agent_exists(&target, &path, json)
            }
            Err(crate::setup_agent::Error::Usage(reason)) => presenter::setup_error(&reason, 2),
            Err(error) => presenter::setup_error(&error.to_string(), 1),
        },
    }
}

#[cfg(test)]
mod config_read_tests {
    use super::{run_with, CliOutput};
    use crate::agents::config_reads;

    fn temp_state_dir() -> std::path::PathBuf {
        static SEQ: std::sync::atomic::AtomicUsize = std::sync::atomic::AtomicUsize::new(0);
        let dir = std::env::temp_dir().join(format!(
            "tsk-cli-config-reads-{}-{}",
            std::process::id(),
            SEQ.fetch_add(1, std::sync::atomic::Ordering::SeqCst)
        ));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).expect("state dir");
        dir
    }

    fn run_counting(args: &[&str]) -> (CliOutput, usize) {
        let before = config_reads();
        let output = run_with(args.iter().copied(), std::io::empty(), false);
        (output, config_reads() - before)
    }

    #[test]
    fn verbs_read_config_toml_at_most_once_and_only_when_they_need_it() {
        let dir = temp_state_dir();
        std::fs::write(
            dir.join("config.toml"),
            "[board]\nme = \"sam\"\n\n[agent.pi]\ncommand = [\"pi\"]\n",
        )
        .expect("config");
        let state = dir.to_str().expect("utf-8 path");
        for args in [
            vec![
                "tsk",
                "add",
                "-t",
                "Write the docs",
                "--desk",
                "--state-dir",
                state,
            ],
            vec![
                "tsk",
                "add",
                "-t",
                "Ship it",
                "--desk",
                "--assignee",
                "pi",
                "--state-dir",
                state,
            ],
            vec![
                "tsk",
                "status",
                "T1",
                "blocked",
                "--why",
                "waiting",
                "--on",
                "pi",
                "--state-dir",
                state,
            ],
            vec![
                "tsk",
                "edit",
                "T1",
                "--assignee",
                "pi",
                "--state-dir",
                state,
            ],
            vec!["tsk", "list", "--state-dir", state],
        ] {
            let (output, reads) = run_counting(&args);
            assert_eq!(output.code, 0, "{args:?}: {}", output.stderr);
            assert!(reads <= 1, "{args:?} read config.toml {reads} times");
        }
        for args in [
            vec!["tsk", "list", "--help"],
            vec!["tsk", "status", "--help"],
            vec!["tsk", "list", "--json", "--state-dir", state],
            vec![
                "tsk",
                "list",
                "--all",
                "--json",
                "--compact",
                "--state-dir",
                state,
            ],
            vec!["tsk", "steps", "T1", "add", "a step", "--state-dir", state],
            vec!["tsk", "archive", "T2", "--state-dir", state],
        ] {
            let (output, reads) = run_counting(&args);
            assert_eq!(output.code, 0, "{args:?}: {}", output.stderr);
            assert_eq!(reads, 0, "{args:?} never needs config.toml");
        }
        let (output, _) = run_counting(&["tsk", "list", "T1", "--state-dir", state]);
        assert!(
            output.stdout.contains("sam"),
            "the lazily read name still shows: {}",
            output.stdout
        );
        let _ = std::fs::remove_dir_all(&dir);
    }
}
