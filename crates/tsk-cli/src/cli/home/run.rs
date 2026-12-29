//! Running a command on the board of Home: the same verbs as on Home itself, on a copy.

use std::io::Read;
use std::path::Path;
use std::rc::Rc;

use super::session::{HomeSession, Setback};
use super::{resolve, Failure};
use crate::cli::context::InvocationContext;
use crate::cli::{args, list, parser, presenter, run_in, verb_help_requested, CliOutput};
use crate::domain::actor_from_env;
use crate::homes::{ClientRoot, ResolvedHome};
use crate::scope::with_projects_elsewhere;

/// How often a command runs again because someone else changed what it was changing.
const TRIES: usize = 8;

/// The verb that never runs again by itself: a person agreed to one text.
const APPROVE: &str = "approve";

/// The verbs that work on the board, wherever that is.
const VERBS: [&str; 13] = [
    "add",
    "approve",
    "archive",
    "artifacts",
    "checks",
    "edit",
    "list",
    "project",
    "reply",
    "status",
    "steps",
    "unarchive",
    "watch",
];

/// The verbs that work on this machine's own agents, worktrees and files, or on the store itself.
const HOME_ONLY: [&str; 5] = ["backup", "clean", "dispatch", "restore", "trash"];

/// What `args` gives on a machine that was joined to a Home. `None` on any other, and for a
/// command that has nothing to do with a board.
pub(crate) fn run(
    args: &[String],
    stdin: &mut impl Read,
    stdin_is_tty: bool,
    terminal_width: Option<usize>,
) -> Option<CliOutput> {
    let verb = args.get(1)?;
    let home_only = HOME_ONLY.contains(&verb.as_str());
    if !(home_only || VERBS.contains(&verb.as_str())) || verb_help_requested(args) {
        return None;
    }
    let state_dir = args::scan_state_dir(args);
    // First: which of several Homes it is for makes no difference to these.
    let only_there = home_only || reaches_an_agent(args) || reads_the_trash(args);
    let is_joined = match ClientRoot::new(&state_dir).is_joined() {
        Ok(is_joined) => is_joined,
        Err(error) => return Some(presenter::home_rejected(verb, &error.into())),
    };
    if is_joined && only_there {
        return Some(refuse(
            verb,
            "home-only",
            "agents, worktrees, backups and the trash are on the board's own machine; run it there",
        ));
    }
    let home = match resolve(&state_dir) {
        Ok(home) => home?,
        Err(error) => return Some(presenter::home_rejected(verb, &error)),
    };
    let output = on_home(args, &home, stdin, stdin_is_tty, terminal_width);
    Some(output.unwrap_or_else(|failure| presenter::home_failed(verb, &failure)))
}

/// Whether a flag asks for work on an agent. What parses with a mistake is refused by its verb.
fn reaches_an_agent(args: &[String]) -> bool {
    match args.get(1).map(String::as_str) {
        Some("status") => parser::parse_flag_status(args)
            .is_ok_and(|status| status.again || status.clean || status.merge || status.send),
        Some("reply") => parser::parse_flag_reply(args).is_ok_and(|reply| reply.send),
        _ => false,
    }
}

/// Whether it lists the deleted tasks. Home shows them to nobody else, and a list without them
/// would say that there are none.
fn reads_the_trash(args: &[String]) -> bool {
    args.get(1).is_some_and(|verb| verb == "list")
        && list::parse(args).is_ok_and(|input| input.deleted)
}

fn refuse(verb: &str, code: &str, message: &str) -> CliOutput {
    presenter::home_failed(
        verb,
        &Failure::Refused {
            code: code.into(),
            message: message.into(),
        },
    )
}

/// `output`, with `notes` where nobody reads them as the answer.
fn with_notes(mut output: CliOutput, notes: &[String]) -> CliOutput {
    for note in notes {
        let note = crate::text::terminal_text(note);
        output.stderr.push_str(&format!("tsk: {note}\n"));
    }
    output
}

fn on_home(
    args: &[String],
    home: &ResolvedHome,
    stdin: &mut impl Read,
    stdin_is_tty: bool,
    terminal_width: Option<usize>,
) -> Result<CliOutput, Failure> {
    // Read once, as the command may run again. Only a plan is ever read from there, and none when
    // it is in a file: what stdin is then may never end.
    let mut piped = Vec::new();
    let reads = parser::parse_flag_add(args).is_ok_and(|add| {
        !add.has_item_flags
            && match &add.file {
                Some(file) => file == Path::new("-"),
                None => !stdin_is_tty,
            }
    });
    if reads {
        let read = stdin.read_to_end(&mut piped);
        read.map_err(|error| Failure::Refused {
            code: "unreadable-plan".into(),
            message: error.to_string(),
        })?;
    }
    let verb = args.get(1).map_or("", String::as_str);
    let session = HomeSession::open(&home.credentials, home.home_dir.clone())?;
    let session = Rc::new(session);
    if session.is_offline() && verb == "watch" {
        return Err(Failure::Away("nobody tells what changes there".into()));
    }
    let input = (&mut *stdin as &mut dyn Read, piped.as_slice());
    on_session(
        args,
        &actor_from_env(),
        &session,
        input,
        (stdin_is_tty, terminal_width),
    )
}

/// Run the command on the board that `session` has, and again once that moved on under it. `input` is
/// what the terminal has to say, for a verb that asks a person, and what was read from it before.
pub(super) fn on_session(
    args: &[String],
    actor: &str,
    session: &Rc<HomeSession>,
    (stdin, piped): (&mut dyn Read, &[u8]),
    (stdin_is_tty, terminal_width): (bool, Option<usize>),
) -> Result<CliOutput, Failure> {
    let verb = args.get(1).map_or("", String::as_str);
    for _ in 0..TRIES {
        let context = InvocationContext::at_home(actor, Rc::clone(session));
        // The same path is another directory on the board's machine.
        let output = with_projects_elsewhere(true, || {
            let mut typed: Box<dyn Read + '_> = match verb {
                APPROVE => Box::new(&mut *stdin),
                _ => Box::new(piped),
            };
            run_in(
                args.to_vec(),
                &mut typed,
                stdin_is_tty,
                terminal_width,
                &context,
            )
        });
        match session.take_setback() {
            None => return Ok(with_notes(output, &session.take_notes())),
            Some(Setback::Failed(failure)) => {
                let output = presenter::home_failed(verb, &failure);
                return Ok(with_notes(output, &session.take_notes()));
            }
            // What the owner agreed to is not there any more. Only they can say so of what is.
            Some(Setback::Overtaken) if verb == APPROVE => {
                let failure = Failure::Refused {
                    code: "task-changed".into(),
                    message: "it was changed meanwhile, and nothing was approved; look at it again"
                        .into(),
                };
                let output = presenter::home_failed(verb, &failure);
                return Ok(with_notes(output, &session.take_notes()));
            }
            Some(Setback::Overtaken) => session.refresh()?,
        }
    }
    Err(Failure::Refused {
        code: "task-changed".into(),
        message: "the board keeps changing; nothing was saved, try again".into(),
    })
}
