//! Argument parsing for the `add` command.

use std::path::PathBuf;

use uuid::Uuid;

use super::checks::ChecksAction;
use super::steps::{StepPlacement, StepsAction};
use crate::domain::{normalize_thread, thread_refusal_message, CheckState, HumanStatus};

/// A direct task operand, either the internal UUID or its human task number.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum TaskAddress {
    Id(Uuid),
    Number(u64),
}

impl TaskAddress {
    /// A notice row is board-only, so no CLI address reaches it, not even its UUID.
    pub fn matches(self, task: &crate::domain::Task) -> bool {
        !task.is_notice()
            && match self {
                Self::Id(id) => task.id == id,
                Self::Number(number) => task.number == Some(number),
            }
    }

    pub fn display(self) -> String {
        match self {
            Self::Number(number) => format!("T{number}"),
            Self::Id(id) => id.to_string(),
        }
    }
}

/// Parse a task UUID, bare-decimal human number, or the displayed `T<number>` form.
pub fn parse_task_address(value: &str) -> Result<TaskAddress, String> {
    let number = value
        .strip_prefix('T')
        .or_else(|| value.strip_prefix('t'))
        .unwrap_or(value);
    if !number.is_empty() && number.bytes().all(|byte| byte.is_ascii_digit()) {
        return number
            .parse::<u64>()
            .map(TaskAddress::Number)
            .map_err(|_| format!("invalid task id {value}"));
    }
    Uuid::parse_str(value)
        .map(TaskAddress::Id)
        .map_err(|_| format!("invalid task id {value}"))
}

/// Parsed `dispatch` input.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct FlagDispatch {
    pub task: Option<TaskAddress>,
    pub again: bool,
    pub base: Option<String>,
    /// `--show-prompt`: print the launch a dispatch would run, launch nothing.
    pub show_prompt: bool,
    pub state_dir: Option<PathBuf>,
    pub help: bool,
    /// `--json`: print a JSON receipt of the change.
    pub json: bool,
    /// `--compact`: with `--json`, leave out null and empty fields.
    pub compact: bool,
}

pub fn parse_flag_dispatch(args: &[String]) -> Result<FlagDispatch, String> {
    if args.get(1).map(String::as_str) != Some("dispatch") {
        return Err("expected dispatch command".into());
    }
    let mut parsed = FlagDispatch {
        task: None,
        again: false,
        base: None,
        show_prompt: false,
        state_dir: None,
        help: false,
        json: false,
        compact: false,
    };
    let mut index = 2;
    while let Some(flag) = args.get(index).map(String::as_str) {
        let value = |name: &str| match args.get(index + 1) {
            Some(value) if !value.starts_with('-') => Ok(value.clone()),
            _ => Err(format!("missing value for {name}")),
        };
        match flag {
            "--again" => {
                parsed.again = true;
                index += 1;
            }
            "--show-prompt" => {
                parsed.show_prompt = true;
                index += 1;
            }
            flag if flag.starts_with("--base=") => {
                parsed.base = Some(flag["--base=".len()..].to_owned());
                index += 1;
            }
            "--base" => {
                parsed.base = Some(value(flag)?);
                index += 2;
            }
            "--json" => {
                parsed.json = true;
                index += 1;
            }
            "--compact" => {
                parsed.compact = true;
                index += 1;
            }
            "--help" => {
                parsed.help = true;
                index += 1;
            }
            flag if flag.starts_with("--state-dir=") => {
                parsed.state_dir = Some(PathBuf::from(&flag["--state-dir=".len()..]));
                index += 1;
            }
            "--state-dir" => {
                parsed.state_dir = Some(PathBuf::from(value(flag)?));
                index += 2;
            }
            flag if flag.starts_with('-') => {
                return Err(format!("unknown dispatch argument {flag}"))
            }
            value => {
                if parsed.task.is_some() {
                    return Err(format!("unexpected dispatch argument {value}"));
                }
                parsed.task = Some(parse_task_address(value)?);
                index += 1;
            }
        }
    }
    if parsed.show_prompt && parsed.again {
        return Err("--show-prompt and --again cannot be combined".into());
    }
    Ok(parsed)
}

/// Parsed `clean` input.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct FlagClean {
    pub task: Option<TaskAddress>,
    /// `--merge`: merge the task's pull request first, then mark it done and clean.
    pub merge: bool,
    pub json: bool,
    pub state_dir: Option<PathBuf>,
    pub help: bool,
    /// `--compact`: with `--json`, leave out null and empty fields.
    pub compact: bool,
}

pub fn parse_flag_clean(args: &[String]) -> Result<FlagClean, String> {
    if args.get(1).map(String::as_str) != Some("clean") {
        return Err("expected clean command".into());
    }
    let mut parsed = FlagClean {
        task: None,
        merge: false,
        json: false,
        state_dir: None,
        help: false,
        compact: false,
    };
    let mut index = 2;
    while let Some(flag) = args.get(index).map(String::as_str) {
        let value = |name: &str| match args.get(index + 1) {
            Some(value) if !value.starts_with('-') => Ok(value.clone()),
            _ => Err(format!("missing value for {name}")),
        };
        match flag {
            "--json" => {
                parsed.json = true;
                index += 1;
            }
            "--merge" => {
                parsed.merge = true;
                index += 1;
            }
            "--compact" => {
                parsed.compact = true;
                index += 1;
            }
            "--help" => {
                parsed.help = true;
                index += 1;
            }
            flag if flag.starts_with("--state-dir=") => {
                parsed.state_dir = Some(PathBuf::from(&flag["--state-dir=".len()..]));
                index += 1;
            }
            "--state-dir" => {
                parsed.state_dir = Some(PathBuf::from(value(flag)?));
                index += 2;
            }
            flag if flag.starts_with('-') => return Err(format!("unknown clean argument {flag}")),
            operand => {
                if parsed.task.is_some() {
                    return Err(format!("unexpected clean argument {operand}"));
                }
                parsed.task = Some(parse_task_address(operand)?);
                index += 1;
            }
        }
    }
    Ok(parsed)
}

/// Parsed `trash` input. Positionals are the action (`restore`) and the task address.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct FlagTrash {
    pub action: Option<TrashAction>,
    pub state_dir: Option<PathBuf>,
    pub help: bool,
}

/// The parsed `trash` action.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum TrashAction {
    Restore { target: TaskAddress },
}

/// Parse `tsk trash` arguments, including argv0 and the `trash` subcommand.
/// One project archive action.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ProjectAction {
    Archive {
        name: String,
    },
    Unarchive {
        name: String,
    },
    /// Set (`Some`) or clear (`None`) a project's title.
    Title {
        name: String,
        title: Option<String>,
    },
}

/// Parsed `tsk project archive|unarchive <name>` input.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct FlagProject {
    pub action: Option<ProjectAction>,
    pub state_dir: Option<PathBuf>,
    pub help: bool,
}

/// Parse `tsk project <action> <name>` arguments, including argv0. Mirrors the
/// two-positional shape of `parse_flag_trash`.
pub fn parse_flag_project(args: &[String]) -> Result<FlagProject, String> {
    if args.get(1).map(String::as_str) != Some("project") {
        return Err("expected project command".into());
    }

    let mut parsed = FlagProject {
        action: None,
        state_dir: None,
        help: false,
    };
    let mut clear = false;
    let mut positionals: Vec<&str> = Vec::new();
    let mut index = 2;
    while let Some(flag) = args.get(index).map(String::as_str) {
        let value = |name: &str| match args.get(index + 1) {
            Some(value) if !value.starts_with('-') => Ok(value.clone()),
            _ => Err(format!("missing value for {name}")),
        };
        match flag {
            "--help" => {
                parsed.help = true;
                index += 1;
            }
            flag if flag.starts_with("--state-dir=") => {
                parsed.state_dir = Some(PathBuf::from(flag["--state-dir=".len()..].to_owned()));
                index += 1;
            }
            "--state-dir" => {
                parsed.state_dir = Some(PathBuf::from(value(flag)?));
                index += 2;
            }
            "--clear" => {
                clear = true;
                index += 1;
            }
            flag if flag.starts_with('-') => {
                return Err(format!("unknown project argument {flag}"))
            }
            positional => {
                if positionals.len() == 3 {
                    return Err(format!("unexpected project argument {positional}"));
                }
                positionals.push(positional);
                index += 1;
            }
        }
    }

    if parsed.help {
        return Ok(parsed);
    }
    if clear && positionals.first() != Some(&"title") {
        return Err("--clear goes with project title".into());
    }
    match positionals.as_slice() {
        [] => {}
        ["title", name, title] if !clear => {
            parsed.action = Some(ProjectAction::Title {
                name: (*name).to_string(),
                title: Some((*title).to_string()),
            });
        }
        ["title", _, _] => return Err("give a title or --clear, not both".into()),
        ["title", name] if clear => {
            parsed.action = Some(ProjectAction::Title {
                name: (*name).to_string(),
                title: None,
            });
        }
        ["title", _] => return Err("project title needs a title or --clear".into()),
        ["title"] => return Err("project name is required".into()),
        [action, _, positional] if *action != "title" => {
            return Err(format!("unexpected project argument {positional}"))
        }
        ["archive", name] => {
            parsed.action = Some(ProjectAction::Archive {
                name: (*name).to_string(),
            });
        }
        ["unarchive", name] => {
            parsed.action = Some(ProjectAction::Unarchive {
                name: (*name).to_string(),
            });
        }
        [action, _] => return Err(format!("unknown project action {action}")),
        [action] => {
            return Err(match *action {
                "archive" | "unarchive" => "project name is required".into(),
                other => format!("unknown project action {other}"),
            })
        }
        _ => unreachable!("positionals are capped at three"),
    }
    Ok(parsed)
}

/// Parsed `archive` / `unarchive` input.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct FlagArchive {
    pub task: Option<TaskAddress>,
    /// Further tasks after the first, archived or unarchived as one set.
    pub more: Vec<TaskAddress>,
    pub state_dir: Option<PathBuf>,
    pub help: bool,
    /// `--json`: print a JSON receipt of the change.
    pub json: bool,
    /// `--compact`: with `--json`, leave out null and empty fields.
    pub compact: bool,
}

/// Parse `tsk archive <task>` / `tsk unarchive <task>` arguments, including argv0.
pub fn parse_flag_archive(args: &[String], verb: &str) -> Result<FlagArchive, String> {
    if args.get(1).map(String::as_str) != Some(verb) {
        return Err(format!("expected {verb} command"));
    }

    let mut parsed = FlagArchive {
        task: None,
        more: Vec::new(),
        state_dir: None,
        help: false,
        json: false,
        compact: false,
    };
    let mut index = 2;
    while let Some(flag) = args.get(index).map(String::as_str) {
        let value = |name: &str| match args.get(index + 1) {
            Some(value) if !value.starts_with('-') => Ok(value.clone()),
            _ => Err(format!("missing value for {name}")),
        };
        match flag {
            "--json" => {
                parsed.json = true;
                index += 1;
            }
            "--compact" => {
                parsed.compact = true;
                index += 1;
            }
            "--help" => {
                parsed.help = true;
                index += 1;
            }
            flag if flag.starts_with("--state-dir=") => {
                parsed.state_dir = Some(PathBuf::from(flag["--state-dir=".len()..].to_owned()));
                index += 1;
            }
            "--state-dir" => {
                parsed.state_dir = Some(PathBuf::from(value(flag)?));
                index += 2;
            }
            flag if flag.starts_with('-') => return Err(format!("unknown {verb} argument {flag}")),
            flag => {
                let task = parse_task_address(flag)?;
                if parsed.task.is_some() {
                    parsed.more.push(task);
                } else {
                    parsed.task = Some(task);
                }
                index += 1;
            }
        }
    }
    Ok(parsed)
}

pub fn parse_flag_trash(args: &[String]) -> Result<FlagTrash, String> {
    if args.get(1).map(String::as_str) != Some("trash") {
        return Err("expected trash command".into());
    }

    let mut parsed = FlagTrash {
        action: None,
        state_dir: None,
        help: false,
    };
    let mut positionals: Vec<&str> = Vec::new();
    let mut index = 2;
    while let Some(flag) = args.get(index).map(String::as_str) {
        let value = |name: &str| match args.get(index + 1) {
            Some(value) if !value.starts_with('-') => Ok(value.clone()),
            _ => Err(format!("missing value for {name}")),
        };
        match flag {
            "--help" => {
                parsed.help = true;
                index += 1;
            }
            flag if flag.starts_with("--state-dir=") => {
                parsed.state_dir = Some(PathBuf::from(flag["--state-dir=".len()..].to_owned()));
                index += 1;
            }
            "--state-dir" => {
                parsed.state_dir = Some(PathBuf::from(value(flag)?));
                index += 2;
            }
            flag if flag.starts_with('-') => return Err(format!("unknown trash argument {flag}")),
            positional => {
                if positionals.len() == 2 {
                    return Err(format!("unexpected trash argument {positional}"));
                }
                positionals.push(positional);
                index += 1;
            }
        }
    }

    if parsed.help {
        return Ok(parsed);
    }
    match positionals.as_slice() {
        [] => {}
        ["restore", address] => {
            parsed.action = Some(TrashAction::Restore {
                target: parse_task_address(address)?,
            });
        }
        [action, _] => return Err(format!("unknown trash action {action}")),
        [action] => {
            return Err(match *action {
                "restore" => "task id is required".into(),
                other => format!("unknown trash action {other}"),
            })
        }
        _ => unreachable!("positionals are capped at two"),
    }
    Ok(parsed)
}

/// Parsed `status` input. Positionals are the task address then the status name.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct FlagStatus {
    pub task: Option<TaskAddress>,
    /// Further tasks after the first: `tsk status T12 T205 ready` changes them as one set.
    pub more: Vec<TaskAddress>,
    pub status: Option<HumanStatus>,
    /// `--reply`: with `started`, answer the open block or review in the same save.
    pub reply: Option<String>,
    /// `--send`: with `--reply`, report how the reply reached the running agent.
    pub send: bool,
    pub clean: bool,
    /// `--merge`: with `done`, merge the task's pull request first; implies `--clean`.
    pub merge: bool,
    /// `--again`: with `started`, relaunch a dispatched task whose agent is gone.
    pub again: bool,
    /// `--no-dispatch`: with `started`, change the status only, never launch.
    pub no_dispatch: bool,
    /// `--force`: with `started`, start a task whose prerequisites are not all done.
    pub force: bool,
    pub state_dir: Option<PathBuf>,
    pub help: bool,
    /// `--json`: print a JSON receipt of the change.
    pub json: bool,
    /// `--compact`: with `--json`, leave out null and empty fields.
    pub compact: bool,
    /// Block reason flags, accepted only with `blocked`.
    pub block: BlockFlags,
}

/// `--why`, `--needs`, `--option` (repeatable) and `--on` for `status <task> blocked`;
/// `--done`, `--check` (repeatable), `--next` and `--on` for `status <task> review`.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct BlockFlags {
    pub why: Option<String>,
    pub needs: Option<String>,
    pub options: Vec<String>,
    pub on: Option<String>,
    pub done: Option<String>,
    pub checks: Vec<String>,
    pub next: Option<String>,
}

impl BlockFlags {
    pub fn is_empty(&self) -> bool {
        !self.has_block_fields() && !self.has_review_fields() && self.on.is_none()
    }

    fn has_block_fields(&self) -> bool {
        self.why.is_some() || self.needs.is_some() || !self.options.is_empty()
    }

    fn has_review_fields(&self) -> bool {
        self.done.is_some() || !self.checks.is_empty() || self.next.is_some()
    }
}

/// Parse `tsk status <task> <status>` arguments, including argv0.
pub fn parse_flag_status(args: &[String]) -> Result<FlagStatus, String> {
    if args.get(1).map(String::as_str) != Some("status") {
        return Err("expected status command".into());
    }

    let mut parsed = FlagStatus {
        task: None,
        more: Vec::new(),
        status: None,
        reply: None,
        send: false,
        clean: false,
        merge: false,
        again: false,
        no_dispatch: false,
        force: false,
        state_dir: None,
        help: false,
        json: false,
        compact: false,
        block: BlockFlags::default(),
    };
    let mut positionals: Vec<&str> = Vec::new();
    let mut index = 2;
    while let Some(flag) = args.get(index).map(String::as_str) {
        let value = |name: &str| match args.get(index + 1) {
            Some(value) if !value.starts_with('-') => Ok(value.clone()),
            _ => Err(format!("missing value for {name}")),
        };
        if let Some((name, inline)) = flag
            .split_once('=')
            .filter(|(name, _)| BLOCK_FLAGS.contains(name))
        {
            set_block_flag(&mut parsed.block, name, inline.to_string())?;
            index += 1;
            continue;
        }
        if BLOCK_FLAGS.contains(&flag) {
            set_block_flag(&mut parsed.block, flag, value(flag)?)?;
            index += 2;
            continue;
        }
        match flag {
            flag if flag.starts_with("--reply=") => {
                parsed.reply = Some(flag["--reply=".len()..].to_owned());
                index += 1;
            }
            "--reply" => {
                parsed.reply = Some(value(flag)?);
                index += 2;
            }
            "--send" => {
                parsed.send = true;
                index += 1;
            }
            "--clean" => {
                parsed.clean = true;
                index += 1;
            }
            "--merge" => {
                parsed.merge = true;
                parsed.clean = true;
                index += 1;
            }
            "--again" => {
                parsed.again = true;
                index += 1;
            }
            "--no-dispatch" => {
                parsed.no_dispatch = true;
                index += 1;
            }
            "--force" => {
                parsed.force = true;
                index += 1;
            }
            "--json" => {
                parsed.json = true;
                index += 1;
            }
            "--compact" => {
                parsed.compact = true;
                index += 1;
            }
            "--help" => {
                parsed.help = true;
                index += 1;
            }
            flag if flag.starts_with("--state-dir=") => {
                parsed.state_dir = Some(PathBuf::from(flag["--state-dir=".len()..].to_owned()));
                index += 1;
            }
            "--state-dir" => {
                parsed.state_dir = Some(PathBuf::from(value(flag)?));
                index += 2;
            }
            flag if flag.starts_with('-') => return Err(format!("unknown status argument {flag}")),
            positional => {
                positionals.push(positional);
                index += 1;
            }
        }
    }

    if parsed.help {
        return Ok(parsed);
    }
    match positionals.as_slice() {
        [] => {}
        [task] => {
            parsed.task = Some(parse_task_address(task)?);
        }
        [tasks @ .., status] => {
            parsed.task = Some(parse_task_address(tasks[0])?);
            for task in &tasks[1..] {
                parsed.more.push(parse_task_address(task)?);
            }
            parsed.status = Some(parse_human_status(status)?);
        }
    }
    if parsed.send && parsed.reply.is_none() {
        return Err("--send requires --reply".into());
    }
    if parsed.reply.is_some()
        && parsed.status.is_some()
        && parsed.status != Some(HumanStatus::Started)
    {
        return Err("--reply requires started status".into());
    }
    if parsed.reply.is_some() && parsed.again {
        return Err("--reply cannot be used with --again".into());
    }
    if !parsed.more.is_empty() {
        if parsed.merge || parsed.clean {
            return Err("--merge and --clean take one task".into());
        }
        if parsed.again {
            return Err("--again takes one task".into());
        }
        if parsed.reply.is_some() {
            return Err("--reply takes one task".into());
        }
        if !parsed.block.is_empty() {
            return Err("block and review flags take one task".into());
        }
    }
    if parsed.merge && parsed.status.is_some() && parsed.status != Some(HumanStatus::Done) {
        return Err("--merge requires done status".into());
    }
    if parsed.clean && parsed.status.is_some() && parsed.status != Some(HumanStatus::Done) {
        return Err("--clean requires done status".into());
    }
    if (parsed.again || parsed.no_dispatch)
        && parsed.status.is_some()
        && parsed.status != Some(HumanStatus::Started)
    {
        return Err("--again and --no-dispatch require started status".into());
    }
    if parsed.again && parsed.no_dispatch {
        return Err("--again and --no-dispatch cannot be combined".into());
    }
    if parsed.force && parsed.status.is_some() && parsed.status != Some(HumanStatus::Started) {
        return Err("--force requires started status".into());
    }
    if parsed.status.is_some() {
        if parsed.block.has_block_fields() && parsed.status != Some(HumanStatus::Blocked) {
            return Err("--why, --needs and --option require blocked status".into());
        }
        if parsed.block.has_review_fields() && parsed.status != Some(HumanStatus::Review) {
            return Err("--done, --check and --next require review status".into());
        }
        if parsed.block.on.is_some()
            && !matches!(
                parsed.status,
                Some(HumanStatus::Blocked | HumanStatus::Review)
            )
        {
            return Err("--on requires blocked or review status".into());
        }
    }
    Ok(parsed)
}

const BLOCK_FLAGS: [&str; 7] = [
    "--why", "--needs", "--option", "--on", "--done", "--check", "--next",
];

fn set_block_flag(block: &mut BlockFlags, flag: &str, value: String) -> Result<(), String> {
    let slot = match flag {
        "--why" => &mut block.why,
        "--needs" => &mut block.needs,
        "--on" => &mut block.on,
        "--done" => &mut block.done,
        "--next" => &mut block.next,
        "--check" => {
            block.checks.push(value);
            return Ok(());
        }
        _ => {
            block.options.push(value);
            return Ok(());
        }
    };
    if slot.replace(value).is_some() {
        return Err(format!("{flag} given more than once"));
    }
    Ok(())
}

/// Parsed `reply` input: the task address then the reply text.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct FlagReply {
    pub task: Option<TaskAddress>,
    pub text: Option<String>,
    pub state_dir: Option<PathBuf>,
    /// `--send`: also deliver the reply to the task's running agent.
    pub send: bool,
    pub help: bool,
    /// `--json`: print a JSON receipt of the change.
    pub json: bool,
    /// `--compact`: with `--json`, leave out null and empty fields.
    pub compact: bool,
}

/// Parse `tsk reply <task> <text>` arguments, including argv0. A text that begins with `-`
/// goes after `--`.
pub fn parse_flag_reply(args: &[String]) -> Result<FlagReply, String> {
    if args.get(1).map(String::as_str) != Some("reply") {
        return Err("expected reply command".into());
    }
    let mut parsed = FlagReply {
        task: None,
        text: None,
        state_dir: None,
        send: false,
        help: false,
        json: false,
        compact: false,
    };
    let mut positionals: Vec<&str> = Vec::new();
    let mut index = 2;
    let mut literal = false;
    while let Some(arg) = args.get(index).map(String::as_str) {
        index += 1;
        if literal || !arg.starts_with('-') {
            if positionals.len() == 2 {
                return Err(format!("unexpected reply argument {arg}"));
            }
            positionals.push(arg);
            continue;
        }
        match arg {
            "--" => literal = true,
            "--help" => parsed.help = true,
            "--json" => parsed.json = true,
            "--compact" => parsed.compact = true,
            "--send" => parsed.send = true,
            flag if flag.starts_with("--state-dir=") => {
                parsed.state_dir = Some(PathBuf::from(&flag["--state-dir=".len()..]));
            }
            "--state-dir" => match args.get(index) {
                Some(value) if !value.starts_with('-') => {
                    parsed.state_dir = Some(PathBuf::from(value));
                    index += 1;
                }
                _ => return Err("missing value for --state-dir".into()),
            },
            flag => return Err(format!("unknown reply argument {flag}")),
        }
    }
    if parsed.help {
        return Ok(parsed);
    }
    if let Some(task) = positionals.first() {
        parsed.task = Some(parse_task_address(task)?);
    }
    parsed.text = positionals.get(1).map(|text| text.to_string());
    Ok(parsed)
}

fn parse_human_status(value: &str) -> Result<HumanStatus, String> {
    match value {
        "open" => Ok(HumanStatus::Open),
        "ready" => Ok(HumanStatus::Ready),
        "start" | "started" => Ok(HumanStatus::Started),
        "blocked" => Ok(HumanStatus::Blocked),
        "review" => Ok(HumanStatus::Review),
        "done" => Ok(HumanStatus::Done),
        other => Err(format!("unknown status {other}")),
    }
}

/// Parsed `edit` input. One positional task address, then title/notes flags.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct FlagEdit {
    pub task: Option<TaskAddress>,
    /// Further tasks after the first, edited as one set.
    pub more: Vec<TaskAddress>,
    pub title: Option<String>,
    pub notes: Option<String>,
    /// `--append-notes`: text added below the stored notes.
    pub append_notes: Option<String>,
    pub assignee: Option<String>,
    pub unassign: bool,
    /// `--thread`: normalized at the argv boundary, like `tsk add --thread`.
    pub thread: Option<String>,
    pub clear_thread: bool,
    pub base: Option<String>,
    pub clear_base: bool,
    /// `--due`: a day as typed. Checked when the edit runs, so a bad date refuses with
    /// `invalid-due` rather than as a usage error.
    pub due: Option<String>,
    pub clear_due: bool,
    /// `--after`, repeatable: the task numbers this task runs after, replacing the list.
    pub after: Vec<u64>,
    pub clear_after: bool,
    /// `--on`: who the open block or review waits on, as typed.
    pub on: Option<String>,
    pub state_dir: Option<PathBuf>,
    pub help: bool,
    /// `--json`: print a JSON receipt of the change.
    pub json: bool,
    /// `--compact`: with `--json`, leave out null and empty fields.
    pub compact: bool,
}

/// Parse one `--assignee` value: a name by the thread rules, with or without a leading `@`.
/// Whether it is you, an agent profile, or a person is decided against `config.toml` later.
pub fn parse_assignee(value: &str) -> Result<String, String> {
    normalize_thread(value.strip_prefix('@').unwrap_or(value))
        .map_err(|error| format!("invalid assignee name · {}", thread_refusal_message(error)))
}

/// Parse one `--thread` value by the thread rules.
fn parse_thread(value: &str) -> Result<String, String> {
    normalize_thread(value)
        .map_err(|error| format!("invalid thread name · {}", thread_refusal_message(error)))
}

/// Parse one `--after` value: a task number, with or without its `T`.
pub fn parse_after_number(value: &str) -> Result<u64, String> {
    let digits = value.strip_prefix(['T', 't']).unwrap_or(value);
    digits
        .parse::<u64>()
        .ok()
        .filter(|number| *number > 0 && digits.bytes().all(|byte| byte.is_ascii_digit()))
        .ok_or_else(|| format!("invalid --after value {value} · use a task number like T12"))
}

/// Parse `tsk edit <task> [<field flags>]` arguments, including argv0.
pub fn parse_flag_edit(args: &[String]) -> Result<FlagEdit, String> {
    if args.get(1).map(String::as_str) != Some("edit") {
        return Err("expected edit command".into());
    }

    let mut parsed = FlagEdit {
        task: None,
        more: Vec::new(),
        title: None,
        notes: None,
        append_notes: None,
        assignee: None,
        unassign: false,
        thread: None,
        clear_thread: false,
        base: None,
        clear_base: false,
        due: None,
        clear_due: false,
        after: Vec::new(),
        clear_after: false,
        on: None,
        state_dir: None,
        help: false,
        json: false,
        compact: false,
    };
    let mut index = 2;
    while let Some(flag) = args.get(index).map(String::as_str) {
        let value = |name: &str| match args.get(index + 1) {
            Some(value) if !value.starts_with('-') => Ok(value.clone()),
            _ => Err(format!("missing value for {name}")),
        };
        match flag {
            flag if flag.starts_with("--title=") => {
                parsed.title = Some(flag["--title=".len()..].to_owned());
                index += 1;
            }
            flag if flag.starts_with("--on=") => {
                parsed.on = Some(flag["--on=".len()..].to_owned());
                index += 1;
            }
            "--on" => {
                parsed.on = Some(value(flag)?);
                index += 2;
            }
            flag if flag.starts_with("--notes=") => {
                parsed.notes = Some(flag["--notes=".len()..].to_owned());
                index += 1;
            }
            "-t" | "--title" => {
                parsed.title = Some(value(flag)?);
                index += 2;
            }
            "-n" | "--notes" => {
                parsed.notes = Some(value(flag)?);
                index += 2;
            }
            flag if flag.starts_with("--append-notes=") => {
                parsed.append_notes = Some(flag["--append-notes=".len()..].to_owned());
                index += 1;
            }
            "--append-notes" => {
                parsed.append_notes = Some(value(flag)?);
                index += 2;
            }
            flag if flag.starts_with("--assignee=") => {
                parsed.assignee = Some(parse_assignee(&flag["--assignee=".len()..])?);
                index += 1;
            }
            "--assignee" => {
                parsed.assignee = Some(parse_assignee(&value(flag)?)?);
                index += 2;
            }
            "--unassign" => {
                parsed.unassign = true;
                index += 1;
            }
            flag if flag.starts_with("--thread=") => {
                parsed.thread = Some(parse_thread(&flag["--thread=".len()..])?);
                index += 1;
            }
            "--thread" => {
                parsed.thread = Some(parse_thread(&value(flag)?)?);
                index += 2;
            }
            "--clear-thread" => {
                parsed.clear_thread = true;
                index += 1;
            }
            flag if flag.starts_with("--base=") => {
                parsed.base = Some(flag["--base=".len()..].to_owned());
                index += 1;
            }
            "--base" => {
                parsed.base = Some(value(flag)?);
                index += 2;
            }
            "--clear-base" => {
                parsed.clear_base = true;
                index += 1;
            }
            flag if flag.starts_with("--due=") => {
                parsed.due = Some(flag["--due=".len()..].to_owned());
                index += 1;
            }
            "--due" => {
                parsed.due = Some(value(flag)?);
                index += 2;
            }
            "--clear-due" => {
                parsed.clear_due = true;
                index += 1;
            }
            flag if flag.starts_with("--after=") => {
                parsed
                    .after
                    .push(parse_after_number(&flag["--after=".len()..])?);
                index += 1;
            }
            "--after" => {
                parsed.after.push(parse_after_number(&value(flag)?)?);
                index += 2;
            }
            "--clear-after" => {
                parsed.clear_after = true;
                index += 1;
            }
            "--json" => {
                parsed.json = true;
                index += 1;
            }
            "--compact" => {
                parsed.compact = true;
                index += 1;
            }
            "--help" => {
                parsed.help = true;
                index += 1;
            }
            flag if flag.starts_with("--state-dir=") => {
                parsed.state_dir = Some(PathBuf::from(flag["--state-dir=".len()..].to_owned()));
                index += 1;
            }
            "--state-dir" => {
                parsed.state_dir = Some(PathBuf::from(value(flag)?));
                index += 2;
            }
            flag if flag.starts_with('-') => return Err(format!("unknown edit argument {flag}")),
            flag => {
                let task = parse_task_address(flag)?;
                if parsed.task.is_some() {
                    parsed.more.push(task);
                } else {
                    parsed.task = Some(task);
                }
                index += 1;
            }
        }
    }
    if parsed.unassign && parsed.assignee.is_some() {
        return Err("--unassign cannot be used with --assignee".into());
    }
    if parsed.clear_thread && parsed.thread.is_some() {
        return Err("--clear-thread cannot be used with --thread".into());
    }
    if parsed.clear_base && parsed.base.is_some() {
        return Err("--clear-base cannot be used with --base".into());
    }
    if parsed.clear_due && parsed.due.is_some() {
        return Err("--clear-due cannot be used with --due".into());
    }
    if parsed.clear_after && !parsed.after.is_empty() {
        return Err("--clear-after cannot be used with --after".into());
    }
    if parsed.append_notes.is_some() && parsed.notes.is_some() {
        return Err("--append-notes cannot be used with --notes".into());
    }
    if parsed
        .append_notes
        .as_deref()
        .is_some_and(|text| text.trim().is_empty())
    {
        return Err("--append-notes needs text".into());
    }
    if !parsed.more.is_empty() {
        let single: Vec<&str> = [
            ("--title", parsed.title.is_some()),
            ("--notes", parsed.notes.is_some()),
            ("--append-notes", parsed.append_notes.is_some()),
            ("--thread", parsed.thread.is_some()),
            ("--clear-thread", parsed.clear_thread),
            ("--due", parsed.due.is_some()),
            ("--clear-due", parsed.clear_due),
        ]
        .into_iter()
        .filter_map(|(flag, set)| set.then_some(flag))
        .collect();
        if let Some(flag) = single.first() {
            return Err(format!(
                "{flag} takes one task; several tasks take --assignee, --unassign, --base, --clear-base, --after, --clear-after, and --on"
            ));
        }
    }
    Ok(parsed)
}

#[cfg(test)]
mod tests {
    use super::{
        parse_flag_add, parse_flag_checks, parse_flag_dispatch, parse_flag_edit, parse_flag_status,
        parse_flag_steps, parse_flag_trash, parse_task_address, FlagEdit, FlagStatus, TaskAddress,
        TrashAction,
    };
    use crate::cli::checks::ChecksAction;
    use crate::cli::steps::{StepPlacement, StepsAction};
    use crate::domain::{CheckState, HumanStatus};

    #[test]
    fn task_addresses_accept_the_displayed_identifier_case_insensitively() {
        assert_eq!(parse_task_address("T30"), Ok(TaskAddress::Number(30)));
        assert_eq!(parse_task_address("t30"), Ok(TaskAddress::Number(30)));
        assert_eq!(parse_task_address("30"), Ok(TaskAddress::Number(30)));
        assert_eq!(TaskAddress::Number(30).display(), "T30");
        assert!(parse_task_address("T-30").is_err());
    }

    #[test]
    fn trash_parse_accepts_restore_with_number_and_flags() {
        let parsed = parse_flag_trash(&[
            "tsk".into(),
            "trash".into(),
            "restore".into(),
            "T7".into(),
            "--state-dir".into(),
            "/tmp/dir".into(),
        ])
        .expect("parse");
        assert_eq!(
            parsed.action,
            Some(TrashAction::Restore {
                target: TaskAddress::Number(7)
            })
        );
        assert_eq!(
            parsed.state_dir.as_deref(),
            Some(std::path::Path::new("/tmp/dir"))
        );

        let parsed =
            parse_flag_trash(&["tsk".into(), "trash".into(), "--help".into()]).expect("parse help");
        assert!(parsed.help);

        assert!(parse_flag_trash(&["tsk".into(), "trash".into(), "restore".into()]).is_err());
        assert!(
            parse_flag_trash(&["tsk".into(), "trash".into(), "bogus".into(), "T1".into()]).is_err()
        );
        assert!(parse_flag_trash(&[
            "tsk".into(),
            "trash".into(),
            "restore".into(),
            "T1".into(),
            "extra".into()
        ])
        .is_err());
    }

    #[test]
    fn merge_requires_done_and_implies_clean() {
        let args = |rest: &[&str]| {
            ["tsk", "status"]
                .iter()
                .chain(rest)
                .map(|arg| arg.to_string())
                .collect::<Vec<_>>()
        };
        let parsed = parse_flag_status(&args(&["T4", "done", "--merge"])).expect("parse");
        assert!(parsed.merge && parsed.clean);
        assert_eq!(
            parse_flag_status(&args(&["T4", "review", "--merge"])).unwrap_err(),
            "--merge requires done status"
        );
        let clean =
            super::parse_flag_clean(&["tsk".into(), "clean".into(), "T4".into(), "--merge".into()])
                .expect("parse");
        assert!(clean.merge);
    }

    #[test]
    fn status_parse_accepts_task_and_status() {
        let parsed = parse_flag_status(&[
            "tsk".into(),
            "status".into(),
            "T4".into(),
            "blocked".into(),
            "--state-dir".into(),
            "/tmp/dir".into(),
        ])
        .expect("parse");
        assert_eq!(
            parsed,
            FlagStatus {
                task: Some(TaskAddress::Number(4)),
                more: Vec::new(),
                status: Some(HumanStatus::Blocked),
                reply: None,
                send: false,
                clean: false,
                merge: false,
                again: false,
                no_dispatch: false,
                force: false,
                state_dir: Some(std::path::PathBuf::from("/tmp/dir")),
                help: false,
                json: false,
                compact: false,
                block: super::BlockFlags::default(),
            }
        );
        assert!(
            parse_flag_status(&["tsk".into(), "status".into(), "T4".into(), "nope".into()])
                .is_err()
        );
        assert!(parse_flag_status(&[
            "tsk".into(),
            "status".into(),
            "T4".into(),
            "blocked".into(),
            "extra".into()
        ])
        .is_err());
        let parsed =
            parse_flag_status(&["tsk".into(), "status".into(), "T4".into(), "start".into()])
                .expect("start alias");
        assert_eq!(parsed.status, Some(HumanStatus::Started));
        let parsed =
            parse_flag_status(&["tsk".into(), "status".into(), "T4".into(), "open".into()])
                .expect("open status");
        assert_eq!(parsed.status, Some(HumanStatus::Open));
        let args = |rest: &[&str]| {
            ["tsk", "status", "T4"]
                .iter()
                .chain(rest)
                .map(|arg| arg.to_string())
                .collect::<Vec<_>>()
        };
        let parsed = parse_flag_status(&args(&["started", "--no-dispatch"])).expect("no dispatch");
        assert!(parsed.no_dispatch && !parsed.again);
        let parsed = parse_flag_status(&args(&["started", "--again"])).expect("again");
        assert!(parsed.again && !parsed.no_dispatch);
        assert!(parse_flag_status(&args(&["ready", "--again"])).is_err());
        assert!(parse_flag_status(&args(&["review", "--no-dispatch"])).is_err());
        assert!(parse_flag_status(&args(&["started", "--again", "--no-dispatch"])).is_err());
    }

    #[test]
    fn status_parse_reads_block_flags_and_their_equals_forms() {
        let args = |rest: &[&str]| {
            ["tsk", "status", "T4"]
                .iter()
                .chain(rest)
                .map(|arg| arg.to_string())
                .collect::<Vec<_>>()
        };
        let parsed = parse_flag_status(&args(&[
            "blocked",
            "--why",
            "which db",
            "--needs=-a decision",
            "--option",
            "postgres",
            "--option=-sqlite",
            "--on",
            "T169",
        ]))
        .expect("parse");
        assert_eq!(
            parsed.block,
            super::BlockFlags {
                why: Some("which db".into()),
                needs: Some("-a decision".into()),
                options: vec!["postgres".into(), "-sqlite".into()],
                on: Some("T169".into()),
                ..super::BlockFlags::default()
            }
        );
        assert!(parse_flag_status(&args(&["ready", "--why", "x"]))
            .unwrap_err()
            .contains("require blocked"));
        assert!(
            parse_flag_status(&args(&["blocked", "--why", "a", "--why", "b"]))
                .unwrap_err()
                .contains("more than once")
        );
        assert!(parse_flag_status(&args(&["blocked", "--why"]))
            .unwrap_err()
            .contains("missing value"));
    }

    #[test]
    fn status_parse_reads_review_flags_and_refuses_them_elsewhere() {
        let args = |rest: &[&str]| {
            ["tsk", "status", "T4"]
                .iter()
                .chain(rest)
                .map(|arg| arg.to_string())
                .collect::<Vec<_>>()
        };
        let parsed = parse_flag_status(&args(&[
            "review",
            "--done",
            "built the card",
            "--check",
            "tests pass",
            "--check=-no flicker",
            "--next=docs",
            "--on",
            "pi",
        ]))
        .expect("parse");
        assert_eq!(
            parsed.block,
            super::BlockFlags {
                done: Some("built the card".into()),
                checks: vec!["tests pass".into(), "-no flicker".into()],
                next: Some("docs".into()),
                on: Some("pi".into()),
                ..super::BlockFlags::default()
            }
        );
        assert!(parse_flag_status(&args(&["blocked", "--done", "x"]))
            .unwrap_err()
            .contains("require review"));
        assert!(parse_flag_status(&args(&["review", "--why", "x"]))
            .unwrap_err()
            .contains("require blocked"));
        assert!(parse_flag_status(&args(&["ready", "--on", "x"]))
            .unwrap_err()
            .contains("--on requires"));
        assert!(
            parse_flag_status(&args(&["review", "--next", "a", "--next", "b"]))
                .unwrap_err()
                .contains("more than once")
        );
    }

    #[test]
    fn reply_parse_takes_a_task_and_text_with_a_literal_separator() {
        let args = |rest: &[&str]| {
            ["tsk", "reply"]
                .iter()
                .chain(rest)
                .map(|arg| arg.to_string())
                .collect::<Vec<_>>()
        };
        let parsed = super::parse_flag_reply(&args(&["T4", "go with postgres"])).expect("parse");
        assert_eq!(parsed.task, Some(TaskAddress::Number(4)));
        assert_eq!(parsed.text.as_deref(), Some("go with postgres"));
        let sent = super::parse_flag_reply(&args(&["T4", "go", "--send"])).expect("--send");
        assert!(sent.send);
        assert!(
            !super::parse_flag_reply(&args(&["T4", "go"]))
                .expect("plain")
                .send
        );
        let parsed = super::parse_flag_reply(&args(&["T4", "--", "-5 degrees"])).expect("--");
        assert_eq!(parsed.text.as_deref(), Some("-5 degrees"));
        assert!(super::parse_flag_reply(&args(&["T4", "-x"])).is_err());
        assert!(super::parse_flag_reply(&args(&["T4", "a", "b"])).is_err());
        assert!(
            super::parse_flag_reply(&args(&["--help"]))
                .expect("help")
                .help
        );
    }

    #[test]
    fn edit_parse_accepts_equals_forms_for_dash_leading_values() {
        let parsed = parse_flag_edit(&[
            "tsk".into(),
            "edit".into(),
            "12".into(),
            "--title=-fix parser".into(),
            "--notes=-5 degrees".into(),
        ])
        .expect("parse");
        assert_eq!(
            parsed,
            FlagEdit {
                task: Some(TaskAddress::Number(12)),
                more: Vec::new(),
                title: Some("-fix parser".into()),
                notes: Some("-5 degrees".into()),
                append_notes: None,
                assignee: None,
                unassign: false,
                thread: None,
                clear_thread: false,
                base: None,
                clear_base: false,
                due: None,
                clear_due: false,
                after: Vec::new(),
                clear_after: false,
                on: None,
                state_dir: None,
                help: false,
                json: false,
                compact: false,
            }
        );
    }

    #[test]
    fn edit_parses_thread_flags_by_the_thread_rules() {
        let args = |rest: &[&str]| {
            ["tsk", "edit", "T5"]
                .iter()
                .chain(rest)
                .map(|arg| (*arg).to_owned())
                .collect::<Vec<_>>()
        };
        let set = parse_flag_edit(&args(&["--thread", "Auth"])).expect("thread");
        assert_eq!(set.thread.as_deref(), Some("auth"));
        assert!(!set.clear_thread);
        let equals = parse_flag_edit(&args(&["--thread=release"])).expect("thread=");
        assert_eq!(equals.thread.as_deref(), Some("release"));
        let clear = parse_flag_edit(&args(&["--clear-thread"])).expect("clear");
        assert!(clear.clear_thread);
        assert_eq!(clear.thread, None);
        let invalid = parse_flag_edit(&args(&["--thread", "two words"])).expect_err("invalid");
        assert!(invalid.starts_with("invalid thread name · "), "{invalid}");
        assert!(parse_flag_edit(&args(&["--thread", "a", "--clear-thread"])).is_err());
        assert!(parse_flag_edit(&args(&["--thread"])).is_err());
    }

    #[test]
    fn edit_parses_repeatable_after_and_status_parses_force() {
        let args = |command: &str, rest: &[&str]| {
            ["tsk", command]
                .iter()
                .chain(rest)
                .map(|arg| arg.to_string())
                .collect::<Vec<_>>()
        };
        let edit =
            parse_flag_edit(&args("edit", &["T5", "--after", "T2", "--after=3"])).expect("after");
        assert_eq!(edit.after, vec![2, 3]);
        assert!(parse_flag_edit(&args("edit", &["T5", "--after", "x2"])).is_err());
        assert!(parse_flag_edit(&args("edit", &["T5", "--after", "0"])).is_err());
        assert!(parse_flag_edit(&args("edit", &["T5", "--after", "2", "--clear-after"])).is_err());
        let append = parse_flag_edit(&args("edit", &["T5", "--append-notes", "more"]))
            .expect("append-notes");
        assert_eq!(append.append_notes.as_deref(), Some("more"));
        assert_eq!(append.notes, None);
        let append = parse_flag_edit(&args("edit", &["T5", "--append-notes=-5 degrees"]))
            .expect("append-notes=");
        assert_eq!(append.append_notes.as_deref(), Some("-5 degrees"));
        assert_eq!(
            parse_flag_edit(&args(
                "edit",
                &["T5", "--notes", "a", "--append-notes", "b"]
            )),
            Err("--append-notes cannot be used with --notes".into())
        );
        assert!(parse_flag_edit(&args("edit", &["T5", "--append-notes=b", "-n", "a"])).is_err());
        assert_eq!(
            parse_flag_edit(&args("edit", &["T5", "--append-notes= "])),
            Err("--append-notes needs text".into())
        );
        assert!(
            parse_flag_edit(&args("edit", &["T5", "--clear-after"]))
                .expect("clear")
                .clear_after
        );
        let parsed =
            parse_flag_status(&args("status", &["T5", "started", "--force"])).expect("force");
        assert!(parsed.force);
        assert!(parse_flag_status(&args("status", &["T5", "done", "--force"])).is_err());
    }

    #[test]
    fn edit_and_dispatch_parse_base_flags() {
        let add = parse_flag_add(&[
            "tsk".into(),
            "add".into(),
            "--title".into(),
            "new".into(),
            "--clear-base".into(),
        ])
        .expect("parse add clear base");
        assert!(add.clear_base);
        assert!(parse_flag_add(&[
            "tsk".into(),
            "add".into(),
            "--title".into(),
            "new".into(),
            "--base".into(),
            "main".into(),
            "--clear-base".into(),
        ])
        .is_err());

        let edit = parse_flag_edit(&[
            "tsk".into(),
            "edit".into(),
            "T12".into(),
            "--base=origin/release".into(),
        ])
        .expect("parse edit base");
        assert_eq!(edit.base.as_deref(), Some("origin/release"));
        assert!(!edit.clear_base);
        assert!(parse_flag_edit(&[
            "tsk".into(),
            "edit".into(),
            "T12".into(),
            "--base".into(),
            "main".into(),
            "--clear-base".into(),
        ])
        .is_err());

        let dispatch = parse_flag_dispatch(&[
            "tsk".into(),
            "dispatch".into(),
            "T12".into(),
            "--base".into(),
            "release".into(),
        ])
        .expect("parse dispatch base");
        assert_eq!(dispatch.base.as_deref(), Some("release"));
    }

    #[test]
    fn steps_parse_places_add_and_move() {
        let args = |rest: &[&str]| {
            ["tsk", "steps", "T2"]
                .iter()
                .chain(rest)
                .map(|arg| arg.to_string())
                .collect::<Vec<_>>()
        };
        assert_eq!(
            parse_flag_steps(&args(&["add", "text", "--before", "ab"]))
                .expect("add before")
                .action,
            Some(StepsAction::Add {
                text: "text".into(),
                at: Some(StepPlacement::Before("ab".into())),
            })
        );
        assert_eq!(
            parse_flag_steps(&args(&["--after=cd", "add", "text"]))
                .expect("add after, flag first")
                .action,
            Some(StepsAction::Add {
                text: "text".into(),
                at: Some(StepPlacement::After("cd".into())),
            })
        );
        assert_eq!(
            parse_flag_steps(&args(&["add", "text"]))
                .expect("plain add")
                .action,
            Some(StepsAction::Add {
                text: "text".into(),
                at: None,
            })
        );
        for (flag, to) in [
            ("--first", StepPlacement::First),
            ("--last", StepPlacement::Last),
        ] {
            assert_eq!(
                parse_flag_steps(&args(&["move", "ab", flag]))
                    .expect("move to an end")
                    .action,
                Some(StepsAction::Move {
                    short_id: "ab".into(),
                    to,
                })
            );
        }
        assert_eq!(
            parse_flag_steps(&args(&["move", "ab"])).unwrap_err(),
            "move needs --before, --after, --first, or --last"
        );
        assert_eq!(
            parse_flag_steps(&args(&["move", "ab", "--first", "--after", "cd"])).unwrap_err(),
            "--after cannot be combined with --first"
        );
        assert_eq!(
            parse_flag_steps(&args(&["toggle", "ab", "--first"])).unwrap_err(),
            "--first only applies to add and move"
        );
        assert_eq!(
            parse_flag_steps(&args(&["move", "ab", "--before"])).unwrap_err(),
            "missing value for --before"
        );
        assert_eq!(
            parse_flag_steps(&args(&["move", "ab", "--before="])).unwrap_err(),
            "missing value for --before"
        );
    }

    #[test]
    fn steps_parse_accepts_rename_and_remove() {
        let parsed = parse_flag_steps(&[
            "tsk".into(),
            "steps".into(),
            "T2".into(),
            "rename".into(),
            "ab".into(),
            "new text".into(),
        ])
        .expect("parse rename");
        assert_eq!(parsed.task, Some(TaskAddress::Number(2)));
        assert_eq!(
            parsed.action,
            Some(StepsAction::Rename {
                short_id: "ab".into(),
                text: "new text".into(),
            })
        );

        let parsed = parse_flag_steps(&[
            "tsk".into(),
            "steps".into(),
            "T2".into(),
            "remove".into(),
            "ab".into(),
        ])
        .expect("parse remove");
        assert_eq!(
            parsed.action,
            Some(StepsAction::Remove {
                short_id: "ab".into(),
            })
        );
        assert!(parse_flag_steps(&[
            "tsk".into(),
            "steps".into(),
            "T2".into(),
            "rename".into(),
            "ab".into()
        ])
        .is_err());
        assert!(parse_flag_steps(&[
            "tsk".into(),
            "steps".into(),
            "T2".into(),
            "add".into(),
            "one".into(),
            "two".into()
        ])
        .is_err());
    }

    /// `--` ends the flags, so step text may start with `-`; flags still go before it.
    #[test]
    fn steps_parse_takes_text_that_starts_with_a_dash_after_double_dash() {
        let args = |rest: &[&str]| {
            ["tsk", "steps", "T2"]
                .iter()
                .chain(rest)
                .map(|arg| arg.to_string())
                .collect::<Vec<_>>()
        };
        assert_eq!(
            parse_flag_steps(&args(&["add", "--first", "--", "-5 degrees"]))
                .expect("add after --")
                .action,
            Some(StepsAction::Add {
                text: "-5 degrees".into(),
                at: Some(StepPlacement::First),
            })
        );
        assert_eq!(
            parse_flag_steps(&args(&["rename", "ab", "--", "--fix parser"]))
                .expect("rename after --")
                .action,
            Some(StepsAction::Rename {
                short_id: "ab".into(),
                text: "--fix parser".into(),
            })
        );
        assert_eq!(
            parse_flag_steps(&args(&["add", "--", "-x", "--first"])).unwrap_err(),
            "unexpected steps argument --first"
        );
        assert_eq!(
            parse_flag_steps(&args(&["add", "-5 degrees"])).unwrap_err(),
            "unknown steps argument -5 degrees"
        );
    }

    #[test]
    fn checks_parse_set_takes_a_position_from_one_and_a_state_word() {
        let args = |rest: &[&str]| {
            ["tsk", "checks"]
                .iter()
                .chain(rest)
                .map(|arg| arg.to_string())
                .collect::<Vec<_>>()
        };
        for (word, state) in [
            ("open", CheckState::Open),
            ("passed", CheckState::Passed),
            ("failed", CheckState::Failed),
        ] {
            let parsed = parse_flag_checks(&args(&["T12", "set", "2", word])).expect(word);
            assert_eq!(parsed.task, Some(TaskAddress::Number(12)));
            assert_eq!(
                parsed.action,
                Some(ChecksAction::Set { position: 2, state })
            );
        }
        let parsed =
            parse_flag_checks(&args(&["--state-dir", "/tmp/x", "T12", "set", "1", "open"]))
                .expect("state dir first");
        assert_eq!(
            parsed.state_dir.as_deref(),
            Some(std::path::Path::new("/tmp/x"))
        );
        assert!(parse_flag_checks(&args(&["--help"])).expect("help").help);

        for (rest, reason) in [
            (&[][..], "task id is required"),
            (&["T12"][..], "checks action is required"),
            (&["T12", "toggle", "1"][..], "unknown checks action toggle"),
            (&["T12", "set"][..], "check position is required"),
            (&["T12", "set", "1"][..], "check state is required"),
            (
                &["T12", "set", "0", "passed"][..],
                "check position must be 1 or more",
            ),
            (
                &["T12", "set", "two", "passed"][..],
                "check position must be 1 or more",
            ),
            (
                &["T12", "set", "1", "done"][..],
                "check state must be open, passed, or failed",
            ),
            (
                &["T12", "set", "1", "Passed"][..],
                "check state must be open, passed, or failed",
            ),
            (
                &["T12", "set", "1", "passed", "x"][..],
                "unexpected checks argument x",
            ),
            (
                &["T12", "set", "-1", "passed"][..],
                "unknown checks argument -1",
            ),
            (
                &["T12", "set", "1", "passed", "--bogus"][..],
                "unknown checks argument --bogus",
            ),
        ] {
            assert_eq!(
                parse_flag_checks(&args(rest)).unwrap_err(),
                reason,
                "{rest:?}"
            );
        }
    }
}

/// Parsed add input. A plan source is selected by `file` or piped stdin.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct FlagAdd {
    pub title: Option<String>,
    pub notes: Option<String>,
    pub project: Option<String>,
    /// Normalized at the argv boundary so add only receives valid thread names.
    pub thread: Option<String>,
    /// Normalized agent name, exact profile validation happens at execution.
    pub assignee: Option<String>,
    pub unassign: bool,
    /// Explicit dispatch base branch, validated after the task scope resolves.
    pub base: Option<String>,
    /// Explicitly keep the new task on default base resolution.
    pub clear_base: bool,
    /// Due day as typed, checked when the task is created.
    pub due: Option<String>,
    /// `--step`, repeatable: steps the new task starts with, in order.
    pub steps: Vec<String>,
    /// `--after`, repeatable: task numbers the new task runs after.
    pub after: Vec<u64>,
    /// `--status`: `open` (the default) or `ready`.
    pub status: Option<HumanStatus>,
    pub global: bool,
    pub json: bool,
    pub state_dir: Option<PathBuf>,
    pub file: Option<PathBuf>,
    pub has_item_flags: bool,
    pub help: bool,
    /// `--compact`: with `--json`, leave out null and empty fields.
    pub compact: bool,
}

/// Parse one `--status` value for a new task: only `open` or `ready`. A start goes through
/// `tsk status`, and the other statuses carry records a new task cannot have.
pub fn parse_add_status(value: &str) -> Result<HumanStatus, String> {
    match value {
        "open" => Ok(HumanStatus::Open),
        "ready" => Ok(HumanStatus::Ready),
        other => Err(format!(
            "--status takes open or ready, not {other}; set other statuses with tsk status after the add"
        )),
    }
}

/// Parse `tsk add` arguments, including argv0 and the `add` subcommand.
pub fn parse_flag_add(args: &[String]) -> Result<FlagAdd, String> {
    if args.get(1).map(String::as_str) != Some("add") {
        return Err("expected add command".into());
    }

    let mut parsed = FlagAdd {
        title: None,
        notes: None,
        project: None,
        thread: None,
        assignee: None,
        unassign: false,
        base: None,
        clear_base: false,
        due: None,
        steps: Vec::new(),
        after: Vec::new(),
        status: None,
        global: false,
        json: false,
        state_dir: None,
        file: None,
        has_item_flags: false,
        help: false,
        compact: false,
    };
    let mut index = 2;
    while let Some(flag) = args.get(index).map(String::as_str) {
        let value = |name: &str| match args.get(index + 1) {
            Some(value) if !value.starts_with('-') => Ok(value.clone()),
            _ => Err(format!("missing value for {name}")),
        };
        let file_value = |name: &str| match args.get(index + 1) {
            Some(value) if value == "-" || !value.starts_with('-') => Ok(value.clone()),
            _ => Err(format!("missing value for {name}")),
        };
        match flag {
            flag if flag.starts_with("--title=") => {
                parsed.title = Some(flag["--title=".len()..].to_owned());
                parsed.has_item_flags = true;
                index += 1;
            }
            flag if flag.starts_with("--notes=") => {
                parsed.notes = Some(flag["--notes=".len()..].to_owned());
                parsed.has_item_flags = true;
                index += 1;
            }
            flag if flag.starts_with("--project=") => {
                parsed.project = Some(flag["--project=".len()..].to_owned());
                parsed.has_item_flags = true;
                index += 1;
            }
            flag if flag.starts_with("--thread=") => {
                parsed.thread = Some(parse_thread(&flag["--thread=".len()..])?);
                parsed.has_item_flags = true;
                index += 1;
            }
            "-t" | "--title" => {
                parsed.title = Some(value(flag)?);
                parsed.has_item_flags = true;
                index += 2;
            }
            "-n" | "--notes" => {
                parsed.notes = Some(value(flag)?);
                parsed.has_item_flags = true;
                index += 2;
            }
            "-p" | "--project" => {
                parsed.project = Some(value(flag)?);
                parsed.has_item_flags = true;
                index += 2;
            }
            "--thread" => {
                parsed.thread = Some(parse_thread(&value(flag)?)?);
                parsed.has_item_flags = true;
                index += 2;
            }
            flag if flag.starts_with("--assignee=") => {
                parsed.assignee = Some(parse_assignee(&flag["--assignee=".len()..])?);
                parsed.has_item_flags = true;
                index += 1;
            }
            "--assignee" => {
                parsed.assignee = Some(parse_assignee(&value(flag)?)?);
                parsed.has_item_flags = true;
                index += 2;
            }
            "--unassign" => {
                parsed.unassign = true;
                parsed.has_item_flags = true;
                index += 1;
            }
            flag if flag.starts_with("--base=") => {
                parsed.base = Some(flag["--base=".len()..].to_owned());
                parsed.has_item_flags = true;
                index += 1;
            }
            "--base" => {
                parsed.base = Some(value(flag)?);
                parsed.has_item_flags = true;
                index += 2;
            }
            "--clear-base" => {
                parsed.clear_base = true;
                parsed.has_item_flags = true;
                index += 1;
            }
            flag if flag.starts_with("--due=") => {
                parsed.due = Some(flag["--due=".len()..].to_owned());
                parsed.has_item_flags = true;
                index += 1;
            }
            "--due" => {
                parsed.due = Some(value(flag)?);
                parsed.has_item_flags = true;
                index += 2;
            }
            flag if flag.starts_with("--step=") => {
                parsed.steps.push(flag["--step=".len()..].to_owned());
                parsed.has_item_flags = true;
                index += 1;
            }
            "--step" => {
                parsed.steps.push(value(flag)?);
                parsed.has_item_flags = true;
                index += 2;
            }
            flag if flag.starts_with("--after=") => {
                parsed
                    .after
                    .push(parse_after_number(&flag["--after=".len()..])?);
                parsed.has_item_flags = true;
                index += 1;
            }
            "--after" => {
                parsed.after.push(parse_after_number(&value(flag)?)?);
                parsed.has_item_flags = true;
                index += 2;
            }
            flag if flag.starts_with("--status=") => {
                parsed.status = Some(parse_add_status(&flag["--status=".len()..])?);
                parsed.has_item_flags = true;
                index += 1;
            }
            "--status" => {
                parsed.status = Some(parse_add_status(&value(flag)?)?);
                parsed.has_item_flags = true;
                index += 2;
            }
            "--desk" => {
                parsed.global = true;
                parsed.has_item_flags = true;
                index += 1;
            }
            "--json" => {
                parsed.json = true;
                index += 1;
            }
            "--compact" => {
                parsed.compact = true;
                index += 1;
            }
            "--help" => {
                parsed.help = true;
                index += 1;
            }
            flag if flag.starts_with("--state-dir=") => {
                parsed.state_dir = Some(PathBuf::from(flag["--state-dir=".len()..].to_owned()));
                index += 1;
            }
            flag if flag.starts_with("--file=") => {
                parsed.file = Some(PathBuf::from(flag["--file=".len()..].to_owned()));
                index += 1;
            }
            "--state-dir" => {
                parsed.state_dir = Some(PathBuf::from(value(flag)?));
                index += 2;
            }
            "--file" => {
                parsed.file = Some(PathBuf::from(file_value(flag)?));
                index += 2;
            }
            _ => return Err(format!("unknown add argument {flag}")),
        }
    }

    if parsed.global && parsed.project.is_some() {
        return Err("--desk cannot be used with --project".into());
    }
    if parsed.unassign && parsed.assignee.is_some() {
        return Err("--unassign cannot be used with --assignee".into());
    }
    if parsed.clear_base && parsed.base.is_some() {
        return Err("--clear-base cannot be used with --base".into());
    }
    if parsed.has_item_flags && parsed.file.is_some() {
        return Err("item flags cannot be used with --file".into());
    }
    Ok(parsed)
}

/// Parsed `steps` input. Flags come first; the positionals are task id, action,
/// and the action's operand.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct FlagSteps {
    pub task: Option<TaskAddress>,
    pub action: Option<StepsAction>,
    pub state_dir: Option<PathBuf>,
    pub help: bool,
    /// `--json`: print a JSON receipt of the change.
    pub json: bool,
    /// `--compact`: with `--json`, leave out null and empty fields.
    pub compact: bool,
}

/// Parse `tsk steps` arguments, including argv0 and the `steps` subcommand.
///
/// Flags may appear anywhere before a `--`; the positionals in order are task id, action,
/// and the action's operand.
pub fn parse_flag_steps(args: &[String]) -> Result<FlagSteps, String> {
    if args.get(1).map(String::as_str) != Some("steps") {
        return Err("expected steps command".into());
    }

    let mut parsed = FlagSteps {
        task: None,
        action: None,
        state_dir: None,
        help: false,
        json: false,
        compact: false,
    };
    let mut positionals: Vec<&str> = Vec::new();
    let mut placement: Option<(String, StepPlacement)> = None;
    let mut place = |flag: &str, value: StepPlacement| {
        if let Some((previous, _)) = &placement {
            return Err(format!("{flag} cannot be combined with {previous}"));
        }
        placement = Some((flag.to_owned(), value));
        Ok(())
    };
    let mut index = 2;
    // After `--`, every argument is a positional, so step text may start with `-`.
    let mut literal = false;
    while let Some(flag) = args.get(index).map(String::as_str) {
        let value = |name: &str| match args.get(index + 1) {
            Some(value) if !value.starts_with('-') => Ok(value.clone()),
            _ => Err(format!("missing value for {name}")),
        };
        match flag {
            positional if literal || !positional.starts_with('-') => {
                positionals.push(positional);
                index += 1;
            }
            "--" => {
                literal = true;
                index += 1;
            }
            "--json" => {
                parsed.json = true;
                index += 1;
            }
            "--compact" => {
                parsed.compact = true;
                index += 1;
            }
            "--help" => {
                parsed.help = true;
                index += 1;
            }
            "--first" => {
                place(flag, StepPlacement::First)?;
                index += 1;
            }
            "--last" => {
                place(flag, StepPlacement::Last)?;
                index += 1;
            }
            "--before" | "--after" => {
                let anchor = value(flag)?;
                place(
                    flag,
                    if flag == "--before" {
                        StepPlacement::Before(anchor)
                    } else {
                        StepPlacement::After(anchor)
                    },
                )?;
                index += 2;
            }
            flag if flag.starts_with("--before=") || flag.starts_with("--after=") => {
                let (name, anchor) = flag.split_once('=').expect("matched an = form");
                if anchor.is_empty() {
                    return Err(format!("missing value for {name}"));
                }
                let anchor = anchor.to_owned();
                place(
                    name,
                    if name == "--before" {
                        StepPlacement::Before(anchor)
                    } else {
                        StepPlacement::After(anchor)
                    },
                )?;
                index += 1;
            }
            flag if flag.starts_with("--state-dir=") => {
                parsed.state_dir = Some(PathBuf::from(flag["--state-dir=".len()..].to_owned()));
                index += 1;
            }
            "--state-dir" => {
                parsed.state_dir = Some(PathBuf::from(value(flag)?));
                index += 2;
            }
            flag => return Err(format!("unknown steps argument {flag}")),
        }
    }

    if !parsed.help {
        if positionals.len() < 2 {
            return Err(if positionals.is_empty() {
                "task id is required".into()
            } else {
                "steps action is required".into()
            });
        }
        let extra = |index: usize| {
            positionals
                .get(index)
                .copied()
                .map(|positional| format!("unexpected steps argument {positional}"))
        };
        let task = parse_task_address(positionals[0])?;
        let action = positionals[1];
        if let Some((flag, _)) = &placement {
            if !matches!(action, "add" | "move") {
                return Err(format!("{flag} only applies to add and move"));
            }
        }
        let placement = placement.map(|(_, placement)| placement);
        parsed.action = Some(match action {
            "add" => {
                if let Some(reason) = extra(3) {
                    return Err(reason);
                }
                StepsAction::Add {
                    text: positionals
                        .get(2)
                        .copied()
                        .map(str::to_owned)
                        .ok_or_else(|| "step text is required".to_owned())?,
                    at: placement,
                }
            }
            "move" => {
                if let Some(reason) = extra(3) {
                    return Err(reason);
                }
                StepsAction::Move {
                    short_id: positionals
                        .get(2)
                        .copied()
                        .map(str::to_owned)
                        .ok_or_else(|| "step short id is required".to_owned())?,
                    to: placement.ok_or_else(|| {
                        "move needs --before, --after, --first, or --last".to_owned()
                    })?,
                }
            }
            "toggle" => {
                if let Some(reason) = extra(3) {
                    return Err(reason);
                }
                StepsAction::Toggle {
                    short_id: positionals
                        .get(2)
                        .copied()
                        .map(str::to_owned)
                        .ok_or_else(|| "step short id is required".to_owned())?,
                }
            }
            "remove" => {
                if let Some(reason) = extra(3) {
                    return Err(reason);
                }
                StepsAction::Remove {
                    short_id: positionals
                        .get(2)
                        .copied()
                        .map(str::to_owned)
                        .ok_or_else(|| "step short id is required".to_owned())?,
                }
            }
            "check" | "uncheck" => {
                let short_ids: Vec<String> =
                    positionals[2..].iter().map(|id| (*id).to_owned()).collect();
                if short_ids.is_empty() {
                    return Err("step short id is required".into());
                }
                StepsAction::Check {
                    short_ids,
                    done: action == "check",
                }
            }
            "rename" => {
                if let Some(reason) = extra(4) {
                    return Err(reason);
                }
                let short_id = positionals
                    .get(2)
                    .copied()
                    .map(str::to_owned)
                    .ok_or_else(|| "step short id is required".to_owned())?;
                let text = positionals
                    .get(3)
                    .copied()
                    .map(str::to_owned)
                    .ok_or_else(|| "step text is required".to_owned())?;
                StepsAction::Rename { short_id, text }
            }
            other => return Err(format!("unknown steps action {other}")),
        });
        parsed.task = Some(task);
    }
    Ok(parsed)
}

/// Parsed `checks` input. The positionals are task id, action, position, and state.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct FlagChecks {
    pub task: Option<TaskAddress>,
    pub action: Option<ChecksAction>,
    pub state_dir: Option<PathBuf>,
    pub help: bool,
    /// `--json`: print a JSON receipt of the change.
    pub json: bool,
    /// `--compact`: with `--json`, leave out null and empty fields.
    pub compact: bool,
}

/// Parse `tsk checks` arguments, including argv0 and the `checks` subcommand. Flags may appear
/// anywhere; the positionals in order are task id, action, check position, and state.
pub fn parse_flag_checks(args: &[String]) -> Result<FlagChecks, String> {
    if args.get(1).map(String::as_str) != Some("checks") {
        return Err("expected checks command".into());
    }

    let mut parsed = FlagChecks {
        task: None,
        action: None,
        state_dir: None,
        help: false,
        json: false,
        compact: false,
    };
    let mut positionals: Vec<&str> = Vec::new();
    let mut index = 2;
    while let Some(arg) = args.get(index).map(String::as_str) {
        match arg {
            positional if !positional.starts_with('-') => {
                positionals.push(positional);
                index += 1;
            }
            "--json" => {
                parsed.json = true;
                index += 1;
            }
            "--compact" => {
                parsed.compact = true;
                index += 1;
            }
            "--help" => {
                parsed.help = true;
                index += 1;
            }
            flag if flag.starts_with("--state-dir=") => {
                parsed.state_dir = Some(PathBuf::from(flag["--state-dir=".len()..].to_owned()));
                index += 1;
            }
            "--state-dir" => match args.get(index + 1) {
                Some(value) if !value.starts_with('-') => {
                    parsed.state_dir = Some(PathBuf::from(value));
                    index += 2;
                }
                _ => return Err("missing value for --state-dir".into()),
            },
            flag => return Err(format!("unknown checks argument {flag}")),
        }
    }

    if parsed.help {
        return Ok(parsed);
    }
    let task = positionals
        .first()
        .ok_or_else(|| "task id is required".to_owned())?;
    let action = positionals
        .get(1)
        .ok_or_else(|| "checks action is required".to_owned())?;
    if *action != "set" {
        return Err(format!("unknown checks action {action}"));
    }
    if positionals
        .get(2)
        .is_some_and(|operand| operand.contains('='))
    {
        let mut pairs: Vec<(usize, CheckState)> = Vec::new();
        for operand in &positionals[2..] {
            let (position, state) = operand
                .split_once('=')
                .ok_or_else(|| format!("expected <n>=<state>, not {operand}"))?;
            let position = parse_check_position(position)?;
            let state = parse_check_state(state)?;
            if pairs.iter().any(|(seen, _)| *seen == position) {
                return Err(format!("check {position} given more than once"));
            }
            pairs.push((position, state));
        }
        parsed.task = Some(parse_task_address(task)?);
        parsed.action = Some(ChecksAction::SetMany(pairs));
        return Ok(parsed);
    }
    if let Some(extra) = positionals.get(4) {
        return Err(format!("unexpected checks argument {extra}"));
    }
    let position = positionals
        .get(2)
        .ok_or_else(|| "check position is required".to_owned())?;
    let state = positionals
        .get(3)
        .ok_or_else(|| "check state is required".to_owned())?;
    let position = parse_check_position(position)?;
    let state = parse_check_state(state)?;
    parsed.task = Some(parse_task_address(task)?);
    parsed.action = Some(ChecksAction::Set { position, state });
    Ok(parsed)
}

fn parse_check_position(position: &str) -> Result<usize, String> {
    position
        .parse::<usize>()
        .ok()
        .filter(|position| *position >= 1)
        .ok_or_else(|| "check position must be 1 or more".to_owned())
}

fn parse_check_state(state: &str) -> Result<CheckState, String> {
    match state {
        "open" => Ok(CheckState::Open),
        "passed" => Ok(CheckState::Passed),
        "failed" => Ok(CheckState::Failed),
        _ => Err("check state must be open, passed, or failed".into()),
    }
}
