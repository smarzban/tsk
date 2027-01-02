//! Read-only headless task listing.

use std::path::PathBuf;

use serde::Serialize;
use uuid::Uuid;

use crate::cli::context::InvocationContext;
use crate::cli::home::words::HomeWords;
use crate::cli::parser::{parse_task_address, TaskAddress};
use crate::cli::{args, common};
use crate::domain::{
    normalize_thread, thread_refusal_message, CheckoutMode, DomainState, EnvId,
    EnvironmentWordError, HumanStatus, TargetEnv, TaskName, TaskScope,
};
use crate::homes::HomeName;
use crate::queue::{arrange_rows, GroupBy, SortBy, ThreadFilter};
use crate::scope::{ArchivedProjects, PathIdentityCache, ProjectNames};
use crate::store::{TaskStore, TrashLine};

/// Parsed `list` input.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ListInput {
    pub project: Option<String>,
    pub global: bool,
    pub all: bool,
    pub done: bool,
    pub deleted: bool,
    pub archived: bool,
    pub open: bool,
    pub ready: bool,
    /// Normalized at the argv boundary so filtering only compares valid names.
    pub thread: Option<String>,
    /// Exact normalized assignee filter: a profile, a person, or `you` (also `me` or your
    /// configured name). Removed profiles remain listable.
    pub assignee: Option<String>,
    /// `--env`: only tasks that run on this environment, as typed.
    pub env: Option<String>,
    /// Unthreaded tasks only: the board filter's `without a thread`.
    pub no_thread: bool,
    /// The board's `g` grouping, applied under each status heading. `None` when the
    /// flag was not given, so an explicit default still meets the view refusals.
    pub group: Option<GroupBy>,
    /// The board's `s` row order inside each group or status heading.
    pub sort: Option<SortBy>,
    /// Tasks addressed by UUID or human number, in the order given: each in full detail.
    pub tasks: Vec<TaskAddress>,
    pub state_dir: Option<PathBuf>,
    /// Which Home it is for, or that it is for all of them.
    pub homes: HomeWords,
    pub help: bool,
    /// `--status a,b`: only these statuses, done included when named.
    pub statuses: Option<Vec<HumanStatus>>,
    /// `--needs-you`: the board's NEEDS YOU rows.
    pub needs_you: bool,
    /// `--in-motion`: the board's IN MOTION rows.
    pub in_motion: bool,
    /// `--on <who>`: an open block or review waiting on this, and the value as typed.
    pub on: Option<(OnFilter, String)>,
    /// `--search` / `-q`: the board's content search words.
    pub search: Option<Vec<String>>,
    /// `--since`: only tasks changed at or after this time.
    pub since: Option<std::time::SystemTime>,
    pub limit: Option<usize>,
    pub offset: Option<usize>,
    /// How the result is printed.
    pub output: ListOutput,
}

/// How `tsk list` prints its result.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct ListOutput {
    pub format: ListFormat,
    /// `--compact`: JSON without empty, null and internal fields.
    pub compact: bool,
    /// `--fields a,b.c`: JSON objects keep only these keys, or these keys inside an object.
    pub fields: Option<Vec<String>>,
    pub include: ListInclude,
    /// `--count`: only the number of matching tasks.
    pub count: bool,
    /// `--summary`: only the per-status counts of matching tasks.
    pub summary: bool,
    /// The Home that the tasks are of, where several are listed: a name goes before each number.
    pub home: Option<HomeName>,
}

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub enum ListFormat {
    #[default]
    Human,
    Json,
    Tsv,
}

/// `--include` parts for a task in full under `--json`.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct ListInclude {
    pub last_closed: bool,
    /// `history` (`Some(None)`, every entry) or `history:<n>` (the newest `n`).
    pub history: Option<Option<usize>>,
    pub past: bool,
    /// The whole dispatch record but its launch command, which `argv` adds.
    pub dispatch: bool,
    pub argv: bool,
    pub ids: bool,
}

impl ListInclude {
    pub fn is_empty(&self) -> bool {
        *self == Self::default()
    }
}

/// Who an open block or review waits on, as `--on` reads it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum OnFilter {
    You,
    Task(u64),
    Agent(String),
    Other(String),
    /// A bare name: an agent profile of that name, or other text equal to it.
    Name(String),
    /// A task of another Home. Nothing on this board waits on that, whatever text looks like it.
    Elsewhere,
}

impl OnFilter {
    fn parse(value: &str) -> Result<Self, String> {
        let value = value.trim();
        if value.is_empty() {
            return Err("missing value for --on".into());
        }
        if crate::domain::is_owner_alias(value) {
            return Ok(Self::You);
        }
        if let Some(number) = value.strip_prefix("task:") {
            return number
                .parse()
                .map(Self::Task)
                .map_err(|_| format!("invalid --on {value}"));
        }
        if let Some(name) = value.strip_prefix("agent:").or(value.strip_prefix('@')) {
            return Ok(Self::Agent(name.to_string()));
        }
        if let Some(text) = value.strip_prefix("other:") {
            return Ok(Self::Other(text.to_string()));
        }
        if let Ok(TaskAddress::Number(number)) = parse_task_address(value) {
            return Ok(Self::Task(number));
        }
        Ok(Self::Name(value.to_string()))
    }

    fn admits(&self, on: &crate::domain::BlockOn, typed: &str) -> bool {
        use crate::domain::BlockOn;
        if *self == Self::Elsewhere {
            return false;
        }
        // Text typed at block time stays other text, so `--on task:32` also finds it.
        if matches!(on, BlockOn::Other(text) if text == typed.trim()) {
            return true;
        }
        match (self, on) {
            (Self::You, BlockOn::You) => true,
            (Self::Task(want), BlockOn::Task(number)) => want == number,
            (Self::Agent(want) | Self::Name(want), BlockOn::Agent(name)) => want == name,
            (Self::Other(want) | Self::Name(want), BlockOn::Other(text)) => want == text,
            _ => false,
        }
    }
}

impl ListInput {
    /// The same, where `--on work:T12` is T12 of the Home at work.
    pub(crate) fn on_own_task(mut self, context: &InvocationContext) -> Self {
        let typed = self.on.as_ref().map(|(_, typed)| typed);
        // What names no task of it stays what it was read as.
        let own = typed.map(|typed| (typed, context.own_task(typed)));
        let own = own.filter(|(typed, own)| typed != own);
        if let Some(own) = own.map(|(_, own)| own.to_string()) {
            if let Ok(filter) = OnFilter::parse(&own) {
                self.on = Some((filter, own));
            }
        }
        self
    }
}

/// The row filters past scope and view: `--status`, `--needs-you`, `--in-motion`, `--on`,
/// `--search` and `--since`.
struct RowFilters<'a> {
    statuses: Option<&'a [HumanStatus]>,
    needs_you: bool,
    in_motion: bool,
    on: Option<&'a (OnFilter, String)>,
    search: Option<&'a [String]>,
    since: Option<std::time::SystemTime>,
}

impl<'a> RowFilters<'a> {
    fn of(input: &'a ListInput) -> Self {
        Self {
            statuses: input.statuses.as_deref(),
            needs_you: input.needs_you,
            in_motion: input.in_motion,
            on: input.on.as_ref(),
            search: input.search.as_deref(),
            since: input.since,
        }
    }

    fn admits(
        &self,
        task: &crate::domain::Task,
        all: &[std::sync::Arc<crate::domain::Task>],
    ) -> bool {
        self.statuses.is_none_or(|set| set.contains(&task.status))
            && (!self.needs_you || crate::queue::is_needs_you(task, all))
            && (!self.in_motion || crate::queue::is_in_motion(task, all))
            && self.on.is_none_or(|on| {
                task.block
                    .as_ref()
                    .filter(|_| matches!(task.status, HumanStatus::Blocked | HumanStatus::Review))
                    .is_some_and(|block| on.0.admits(&block.on, &on.1))
            })
            && self
                .search
                .is_none_or(|words| crate::queue::task_matches(task, words))
            && self.since.is_none_or(|since| last_change(task) >= since)
    }
}

/// When a task last changed: its last write or its newest event, whichever is later.
fn last_change(task: &crate::domain::Task) -> std::time::SystemTime {
    task.history
        .iter()
        .map(|event| event.at)
        .fold(task.updated_at, std::cmp::max)
}

/// The mutually exclusive task set requested by `list`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum ListView {
    Open,
    Done,
    Deleted,
    Archived,
}

/// A list failure after parsing and before presenting output.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ListError {
    Store(String),
    /// A well-formed task address that addresses no task in the store.
    UnknownTask(TaskAddress),
    /// A bare `-p` name that matches more than one project; the refusal message.
    UnknownProject(String),
    /// `--env` names no environment; the refusal message.
    UnknownEnvironment(String),
}

/// One task visible to the list command.
#[derive(Debug, Serialize)]
pub(crate) struct ListRow {
    pub(crate) id: Uuid,
    #[serde(flatten)]
    pub(crate) number: TaskName,
    pub(crate) title: String,
    pub(crate) status: HumanStatus,
    pub(crate) project: Option<String>,
    /// The project's title, left out when the project has none.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub(crate) project_title: Option<String>,
    pub(crate) thread: Option<String>,
    pub(crate) assignee: Option<String>,
    /// `agent` or `person` (you, or a named person); `null` when unassigned.
    pub(crate) assignee_kind: Option<&'static str>,
    pub(crate) base: Option<String>,
    /// The name of the environment it runs on; the key is absent for this machine.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub(crate) env: Option<String>,
    /// Where its agent works; the key is absent when that is left to the settings.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub(crate) checkout: Option<CheckoutMode>,
    /// Whether its launch there is `approved`, or that is `needed`; the key is absent where none is
    /// ahead.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub(crate) approval: Option<&'static str>,
    /// The due day, `YYYY-MM-DD`; the key is absent when the task has none.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub(crate) due: Option<String>,
    /// The tasks this one runs after, in its own order, each with whether it is done.
    pub(crate) after: Vec<AfterLink>,
    /// The live tasks that run after this one (read-only, derived from their `after`).
    pub(crate) before: Vec<u64>,
    /// Checked steps and all steps, for every task; zero when it has none.
    pub(crate) steps_done: usize,
    pub(crate) steps_total: usize,
    /// Whether the board shows this task under NEEDS YOU, for `--summary`.
    #[serde(skip)]
    pub(crate) needs_you: bool,
    /// `archived` / `project archived` mark, set only in the archived view.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub(crate) archived: Option<&'static str>,
    /// The open block's reason, painted as `blocked: <why>` by the human listing only.
    #[serde(skip)]
    pub(crate) blocked_why: Option<String>,
    /// The open block or review round, which JSON rows carry as `block` or `review`.
    #[serde(skip)]
    pub(crate) record: Option<crate::domain::Block>,
    /// Painted group label (`herdr-tsk`, `desk`, `#release`, `no thread`), set only
    /// under `--group`.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub(crate) group: Option<String>,
}

/// One prerequisite of a listed task. A number no live task carries any more reads as done:
/// nothing waits on it.
#[derive(Debug)]
pub(crate) struct AfterLink {
    pub(crate) name: TaskName,
    pub(crate) done: bool,
    /// It was made on a device, and Home has not numbered it yet.
    pub(crate) pending: bool,
}

/// `{"task": 12, "done": false}`. One without a number has `null` there and its `handle` beside.
impl Serialize for AfterLink {
    fn serialize<S: serde::Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
        use serde::ser::SerializeMap;
        let mut map = serializer.serialize_map(None)?;
        map.serialize_entry("task", &self.name.number())?;
        if let TaskName::Local(handle) = self.name {
            map.serialize_entry("handle", &handle.to_string())?;
        }
        map.serialize_entry("done", &self.done)?;
        if self.pending {
            map.serialize_entry("pending", &true)?;
        }
        map.end()
    }
}

/// Complete detail attached only to a direct single-task listing.
#[derive(Debug)]
pub(crate) struct DirectTaskDetails {
    pub(crate) notes: Option<String>,
    pub(crate) steps: Vec<crate::cli::steps::StepLine>,
    pub(crate) artifacts: Vec<crate::domain::Artifact>,
    pub(crate) dispatch: Option<crate::domain::Dispatch>,
    pub(crate) block: Option<crate::domain::Block>,
    pub(crate) past_blocks: Vec<crate::domain::Block>,
    /// Every event, oldest first, for the JSON `activity` list.
    pub(crate) history: Vec<crate::domain::TaskEvent>,
    /// The paper trail, newest first, for the human listing.
    pub(crate) trail: Vec<crate::activity::TrailEntry>,
}

/// Read-only result for the list command.
#[derive(Debug)]
pub struct ListResult {
    pub(crate) rows: Vec<ListRow>,
    pub(crate) view: ListView,
    pub(crate) include_scope: bool,
    /// The grouping the rows carry labels for; rows drop that dimension.
    pub(crate) group: GroupBy,
    /// A non-recent sort orders rows across scopes, so `--all` drops its scope groups.
    pub(crate) sort: SortBy,
    /// Notes and step lines for one directly addressed task; absent for filtered listings.
    pub(crate) direct: Option<DirectTaskDetails>,
}

/// Parse `tsk list` arguments, including argv0 and the `list` subcommand.
pub fn parse(args: &[String]) -> Result<ListInput, String> {
    parse_verb(args, "list", false)
}

/// Parse list's scope, filter and output flags for `verb`, which reads them as `list` does
/// and names itself in refusals. `operand_filters` lets task operands take the row filters
/// (`--status`, `--needs-you`, `--in-motion`, `--on`, `--search`), as `watch` does.
pub(crate) fn parse_verb(
    args: &[String],
    verb: &str,
    operand_filters: bool,
) -> Result<ListInput, String> {
    let mut cursor = args::ArgCursor::for_verb(args, verb)?;

    let mut input = ListInput {
        project: None,
        global: false,
        all: false,
        done: false,
        deleted: false,
        archived: false,
        open: false,
        ready: false,
        thread: None,
        assignee: None,
        env: None,
        no_thread: false,
        group: None,
        sort: None,
        tasks: Vec::new(),
        state_dir: None,
        homes: HomeWords::default(),
        help: false,
        statuses: None,
        needs_you: false,
        in_motion: false,
        on: None,
        search: None,
        since: None,
        limit: None,
        offset: None,
        output: ListOutput::default(),
    };
    let mut json = false;
    let mut format: Option<ListFormat> = None;
    // Single-valued flags refuse a second occurrence instead of keeping the last value.
    let mut seen = args::OnceFlags::default();
    let mut once = |name: &'static str| seen.record(name);
    while let Some(flag) = cursor.peek() {
        if flag == "-p" || args::is_flag(flag, "--project") {
            once("--project")?;
            input.project = cursor.take_short_or_long_value("-p", "--project")?;
            continue;
        }
        if args::is_flag(flag, "--thread") {
            once("--thread")?;
            let raw = cursor
                .take_value_flag("--thread")?
                .expect("matched --thread");
            input.thread = Some(normalize_thread(&raw).map_err(|error| {
                format!("invalid thread name · {}", thread_refusal_message(error))
            })?);
            continue;
        }
        if args::is_flag(flag, "--assignee") {
            once("--assignee")?;
            let raw = cursor
                .take_value_flag("--assignee")?
                .expect("matched --assignee");
            input.assignee = Some(assignee_filter(&raw)?);
            continue;
        }
        if args::is_flag(flag, "--env") {
            once("--env")?;
            input.env = cursor.take_value_flag("--env")?;
            continue;
        }
        if args::is_flag(flag, "--group") {
            once("--group")?;
            let raw = cursor.take_value_flag("--group")?.expect("matched --group");
            input.group = Some(parse_group(&raw)?);
            continue;
        }
        if args::is_flag(flag, "--sort") {
            once("--sort")?;
            let raw = cursor.take_value_flag("--sort")?.expect("matched --sort");
            input.sort = Some(parse_sort(&raw)?);
            continue;
        }
        if args::is_flag(flag, "--state-dir") {
            once("--state-dir")?;
            input.state_dir = cursor.take_state_dir()?;
            continue;
        }
        if cursor.take_home()? {
            continue;
        }
        match flag {
            "--json" => {
                json = true;
                cursor.advance();
            }
            "--compact" => {
                input.output.compact = true;
                cursor.advance();
            }
            "--count" => {
                input.output.count = true;
                cursor.advance();
            }
            "--summary" => {
                input.output.summary = true;
                cursor.advance();
            }
            "--needs-you" => {
                input.needs_you = true;
                cursor.advance();
            }
            "--in-motion" => {
                input.in_motion = true;
                cursor.advance();
            }
            "--on-deck" => {
                input.ready = true;
                cursor.advance();
            }
            flag if flag.contains('=')
                && VALUE_FLAGS.contains(&flag.split_once('=').expect("has =").0) =>
            {
                let (name, inline) = flag.split_once('=').expect("has =");
                if name == "--on" {
                    cursor.note_on(inline);
                }
                set_value_flag(&mut input, &mut format, &mut once, name, inline)?;
                cursor.advance();
            }
            flag if VALUE_FLAGS.contains(&flag) => {
                let value = cursor.next_value(flag)?;
                if flag == "--on" {
                    cursor.note_on(&value);
                }
                set_value_flag(&mut input, &mut format, &mut once, flag, &value)?;
            }
            "--no-thread" => {
                input.no_thread = true;
                cursor.advance();
            }
            "--desk" => {
                input.global = true;
                cursor.advance();
            }
            "--all" => {
                input.all = true;
                cursor.advance();
            }
            "--all-homes" => {
                cursor.homes.all = true;
                cursor.advance();
            }
            "--done" => {
                input.done = true;
                cursor.advance();
            }
            "--deleted" => {
                input.deleted = true;
                cursor.advance();
            }
            "--archived" => {
                input.archived = true;
                cursor.advance();
            }
            "--open" => {
                input.open = true;
                cursor.advance();
            }
            "--ready" => {
                input.ready = true;
                cursor.advance();
            }
            "--help" | "-h" => {
                input.help = true;
                cursor.advance();
            }
            flag if !flag.starts_with('-') => {
                let task = cursor.task(flag)?;
                if !input.tasks.contains(&task) {
                    input.tasks.push(task);
                }
                cursor.advance();
            }
            _ => return Err(format!("unknown {verb} argument {flag}")),
        }
    }
    input.homes = cursor.homes;

    if input.homes.all {
        if input.homes.flag.is_some() {
            return Err("--all-homes cannot be used with --home".into());
        }
        if !input.tasks.is_empty() {
            return Err(
                "task operand cannot be used with --all-homes: each Home numbers its own tasks"
                    .into(),
            );
        }
        // The directory it is given in belongs to one of them at most.
        input.all |= !input.global && input.project.is_none();
    }
    if !input.tasks.is_empty()
        && (input.all
            || input.global
            || input.project.is_some()
            || input.thread.is_some()
            || input.assignee.is_some()
            || input.env.is_some()
            || input.no_thread)
    {
        return Err(
            "task operand cannot be used with --project, --desk, --all, --thread, --no-thread, --assignee, or --env"
                .into(),
        );
    }
    if !input.tasks.is_empty() && (input.done || input.deleted) {
        return Err("task operand cannot be used with --done or --deleted".into());
    }
    if input.all && (input.global || input.project.is_some()) {
        return Err("--all cannot be used with --project or --desk".into());
    }
    if input.global && input.project.is_some() {
        return Err("--desk cannot be used with --project".into());
    }
    if !input.tasks.is_empty() && (input.done || input.deleted || input.archived) {
        return Err("task operand cannot be used with --done, --deleted, or --archived".into());
    }
    if !input.tasks.is_empty() && (input.open || input.ready) {
        return Err("task operand cannot be used with --open or --ready".into());
    }
    if input.done && input.deleted {
        return Err("--done cannot be used with --deleted".into());
    }
    if input.archived && (input.done || input.deleted) {
        return Err("--archived cannot be used with --done or --deleted".into());
    }
    if input.open && input.ready {
        return Err("--open cannot be used with --ready".into());
    }
    if (input.open || input.ready) && (input.done || input.deleted || input.archived) {
        return Err(
            "--open and --ready cannot be used with --done, --deleted, or --archived".into(),
        );
    }
    let arranged = input.group.is_some() || input.sort.is_some();
    if !input.tasks.is_empty() && arranged {
        return Err("task operand cannot be used with --group or --sort".into());
    }
    if input.thread.is_some() && input.no_thread {
        return Err("--no-thread cannot be used with --thread".into());
    }
    if arranged && (input.done || input.deleted || input.archived) {
        // The board never groups or sorts the done drawer or the archived group.
        return Err(
            "--group and --sort cannot be used with --done, --deleted, or --archived".into(),
        );
    }
    // Like the board, never arrange by a dimension every row already shares. Without
    // --all the listing is one scope (a project or the desk), so it has one project.
    if (input.thread.is_some() || input.no_thread)
        && (input.group == Some(GroupBy::Thread) || input.sort == Some(SortBy::Thread))
    {
        let flag = if input.no_thread {
            "--no-thread"
        } else {
            "--thread"
        };
        return Err(format!(
            "--group thread and --sort thread cannot be used with {flag}"
        ));
    }
    if input.assignee.is_some()
        && (input.group == Some(GroupBy::Assignee) || input.sort == Some(SortBy::Assignee))
    {
        return Err("--group assignee and --sort assignee cannot be used with --assignee".into());
    }
    if !input.all && (input.group == Some(GroupBy::Project) || input.sort == Some(SortBy::Project))
    {
        return Err("--group project and --sort project need --all".into());
    }
    validate_agent_flags(&mut input, json, format, operand_filters)?;
    Ok(input)
}

/// `tsk list` flags that take a value, also spelled `--flag=<value>`.
const VALUE_FLAGS: [&str; 10] = [
    "--status",
    "--on",
    "--search",
    "-q",
    "--since",
    "--limit",
    "--offset",
    "--fields",
    "--include",
    "--format",
];

fn set_value_flag(
    input: &mut ListInput,
    format: &mut Option<ListFormat>,
    once: &mut impl FnMut(&'static str) -> Result<(), String>,
    name: &str,
    value: &str,
) -> Result<(), String> {
    match name {
        "--status" => {
            once("--status")?;
            input.statuses = Some(parse_statuses(value)?);
        }
        "--on" => {
            once("--on")?;
            input.on = Some((OnFilter::parse(value)?, value.to_string()));
        }
        "--search" | "-q" => {
            once("--search")?;
            let words = crate::queue::search_words(value);
            if words.is_empty() {
                return Err("--search needs at least one word".into());
            }
            input.search = Some(words);
        }
        "--since" => {
            once("--since")?;
            input.since = Some(parse_since(value, std::time::SystemTime::now())?);
        }
        "--limit" => {
            once("--limit")?;
            input.limit = Some(parse_count("--limit", value)?);
        }
        "--offset" => {
            once("--offset")?;
            input.offset = Some(parse_count("--offset", value)?);
        }
        "--fields" => {
            once("--fields")?;
            let fields = csv(value);
            if fields.is_empty() {
                return Err("--fields needs at least one field name".into());
            }
            input.output.fields = Some(fields);
        }
        "--include" => {
            once("--include")?;
            input.output.include = parse_include(value)?;
        }
        _ => {
            once("--format")?;
            *format = Some(match value {
                "json" => ListFormat::Json,
                "tsv" => ListFormat::Tsv,
                "human" => ListFormat::Human,
                _ => {
                    return Err(format!(
                        "unknown --format {value}, expected json, tsv, or human"
                    ))
                }
            });
        }
    }
    Ok(())
}

fn csv(value: &str) -> Vec<String> {
    value
        .split(',')
        .map(str::trim)
        .filter(|part| !part.is_empty())
        .map(str::to_string)
        .collect()
}

fn parse_statuses(value: &str) -> Result<Vec<HumanStatus>, String> {
    let mut statuses = Vec::new();
    for word in csv(value) {
        let status = super::parser::parse_human_status("--status", &word)?;
        if !statuses.contains(&status) {
            statuses.push(status);
        }
    }
    if statuses.is_empty() {
        return Err("--status needs at least one status".into());
    }
    Ok(statuses)
}

fn parse_count(name: &str, value: &str) -> Result<usize, String> {
    value
        .parse::<usize>()
        .map_err(|_| format!("{name} needs a whole number, got {value}"))
}

fn parse_include(value: &str) -> Result<ListInclude, String> {
    let mut include = ListInclude::default();
    let parts = csv(value);
    if parts.is_empty() {
        return Err("--include needs at least one part".into());
    }
    for part in parts {
        match part.as_str() {
            "last-closed" => include.last_closed = true,
            "past" => include.past = true,
            "dispatch" => include.dispatch = true,
            "argv" => include.argv = true,
            "ids" => include.ids = true,
            "history" => include.history = Some(None),
            other => match other.strip_prefix("history:") {
                Some(count) => include.history = Some(Some(parse_count("--include history", count)?)),
                None => {
                    return Err(format!(
                        "unknown --include {other}, expected last-closed, history, history:<n>, past, dispatch, argv, or ids"
                    ))
                }
            },
        }
    }
    Ok(include)
}

/// Read `--since`: an RFC 3339 time (`2026-12-01T09:30:00Z`), a day (`2026-12-01`, from its
/// start in UTC), or an age back from `now` (`30m`, `24h`, `7d`).
pub(crate) fn parse_since(
    value: &str,
    now: std::time::SystemTime,
) -> Result<std::time::SystemTime, String> {
    use std::time::{Duration, UNIX_EPOCH};
    let refused = || {
        format!("invalid --since {value}, expected a time (2026-12-01T09:30:00Z), a day (2026-12-01), or an age (30m, 24h, 7d)")
    };
    let unit = value.chars().last().ok_or_else(refused)?;
    let seconds = match unit {
        's' => Some(1),
        'm' => Some(60),
        'h' => Some(3_600),
        'd' => Some(86_400),
        'w' => Some(604_800),
        _ => None,
    };
    if let Some(seconds) = seconds {
        let amount = &value[..value.len() - 1];
        if !amount.is_empty() && amount.bytes().all(|byte| byte.is_ascii_digit()) {
            let amount: u64 = amount.parse().map_err(|_| refused())?;
            let age = amount.checked_mul(seconds).ok_or_else(refused)?;
            return Ok(now
                .checked_sub(Duration::from_secs(age))
                .unwrap_or(UNIX_EPOCH));
        }
    }
    let (day, time) = match value.split_once(['T', 't', ' ']) {
        Some((day, time)) => (day, Some(time)),
        None => (value, None),
    };
    let day = crate::domain::parse_due(day).map_err(|_| refused())?;
    let field = |range: std::ops::Range<usize>| day[range].parse::<i64>().expect("padded digits");
    let days = days_from_civil(field(0..4), field(5..7), field(8..10));
    let mut seconds = days * 86_400;
    let mut nanos = 0u32;
    if let Some(time) = time {
        let (clock, offset) = split_offset(time).ok_or_else(refused)?;
        let (clock, fraction) = match clock.split_once('.') {
            Some((clock, fraction)) => (clock, Some(fraction)),
            None => (clock, None),
        };
        let parts: Vec<&str> = clock.split(':').collect();
        let [hour, minute, second] = parts.as_slice() else {
            return Err(refused());
        };
        let two = |text: &str, max: i64| -> Option<i64> {
            (text.len() == 2 && text.bytes().all(|byte| byte.is_ascii_digit()))
                .then(|| text.parse::<i64>().expect("digits"))
                .filter(|number| *number <= max)
        };
        let (Some(hour), Some(minute), Some(second)) =
            (two(hour, 23), two(minute, 59), two(second, 60))
        else {
            return Err(refused());
        };
        if let Some(fraction) = fraction {
            if fraction.is_empty() || !fraction.bytes().all(|byte| byte.is_ascii_digit()) {
                return Err(refused());
            }
            let digits: String = fraction
                .chars()
                .chain(std::iter::repeat('0'))
                .take(9)
                .collect();
            nanos = digits.parse().expect("nine digits");
        }
        seconds += hour * 3_600 + minute * 60 + second - offset;
    }
    let seconds = u64::try_from(seconds).map_err(|_| refused())?;
    Ok(UNIX_EPOCH + Duration::new(seconds, nanos))
}

/// Split `HH:MM:SS[.f]` from its zone: `Z`, or `+HH:MM` / `-HH:MM` (seconds east of UTC).
fn split_offset(time: &str) -> Option<(&str, i64)> {
    if let Some(clock) = time.strip_suffix(['Z', 'z']) {
        return Some((clock, 0));
    }
    let sign_at = time.rfind(['+', '-'])?;
    let (clock, zone) = time.split_at(sign_at);
    let sign = if zone.starts_with('-') { -1 } else { 1 };
    let (hours, minutes) = zone[1..].split_once(':')?;
    let hours: i64 = hours.parse().ok().filter(|_| hours.len() == 2)?;
    let minutes: i64 = minutes.parse().ok().filter(|_| minutes.len() == 2)?;
    Some((clock, sign * (hours * 3_600 + minutes * 60)))
}

/// Days since the Unix epoch for a civil date (Howard Hinnant's algorithm).
fn days_from_civil(year: i64, month: i64, day: i64) -> i64 {
    let year = if month <= 2 { year - 1 } else { year };
    let era = year.div_euclid(400);
    let yoe = year - era * 400;
    let month_from_march = (month + 9) % 12;
    let doy = (153 * month_from_march + 2) / 5 + day - 1;
    let doe = yoe * 365 + yoe / 4 - yoe / 100 + doy;
    era * 146_097 + doe - 719_468
}

/// Refuse agent-output and filter flags that do not fit together, and settle the format.
fn validate_agent_flags(
    input: &mut ListInput,
    json: bool,
    format: Option<ListFormat>,
    operand_filters: bool,
) -> Result<(), String> {
    input.output.format = match (json, format) {
        (true, Some(ListFormat::Tsv | ListFormat::Human)) => {
            return Err("--json cannot be used with --format tsv or --format human".into())
        }
        (true, _) => ListFormat::Json,
        (false, format) => format.unwrap_or_default(),
    };
    let output = &input.output;
    let json = output.format == ListFormat::Json;
    let direct = !input.tasks.is_empty();
    if output.compact && !json {
        return Err("--compact needs --json".into());
    }
    if output.fields.is_some() && !json {
        return Err("--fields needs --json".into());
    }
    let include_fits = direct && json;
    if !output.include.is_empty() && !include_fits {
        return Err("--include needs a task operand and --json".into());
    }
    if output.count && output.summary {
        return Err("--count cannot be used with --summary".into());
    }
    if output.count || output.summary {
        let flag = if output.count { "--count" } else { "--summary" };
        if direct {
            return Err(format!("task operand cannot be used with {flag}"));
        }
        if output.compact
            || output.fields.is_some()
            || output.format == ListFormat::Tsv
            || input.limit.is_some()
            || input.offset.is_some()
        {
            return Err(format!(
                "{flag} cannot be used with --compact, --fields, --format tsv, --limit, or --offset"
            ));
        }
    }
    let filtered = input.statuses.is_some()
        || input.needs_you
        || input.in_motion
        || input.on.is_some()
        || input.search.is_some()
        || input.since.is_some()
        || input.limit.is_some()
        || input.offset.is_some();
    let row_filtered_only =
        input.since.is_none() && input.limit.is_none() && input.offset.is_none();
    if direct && filtered && !(operand_filters && row_filtered_only) {
        return Err(
            "task operand cannot be used with --status, --needs-you, --in-motion, --on, --search, --since, --limit, or --offset"
                .into(),
        );
    }
    if input.statuses.is_some()
        && (input.open || input.ready || input.done || input.deleted || input.archived)
    {
        return Err(
            "--status cannot be used with --open, --ready, --on-deck, --done, --deleted, or --archived"
                .into(),
        );
    }
    let waiting = input.needs_you || input.in_motion || input.on.is_some();
    if waiting && (input.done || input.deleted || input.archived) {
        return Err(
            "--needs-you, --in-motion and --on cannot be used with --done, --deleted, or --archived"
                .into(),
        );
    }
    if waiting && (input.open || input.ready) {
        return Err(
            "--needs-you, --in-motion and --on cannot be used with --open, --ready, or --on-deck"
                .into(),
        );
    }
    if input.needs_you && input.in_motion {
        return Err("--needs-you cannot be used with --in-motion".into());
    }
    // A --status list that shares no status with the waiting filter matches nothing.
    if let Some(statuses) = &input.statuses {
        let any = |wanted: &[HumanStatus]| statuses.iter().any(|status| wanted.contains(status));
        let waiting_on = [HumanStatus::Blocked, HumanStatus::Review];
        if (input.needs_you || input.on.is_some()) && !any(&waiting_on) {
            return Err("--needs-you and --on need --status to include blocked or review".into());
        }
        if input.in_motion
            && !any(&[
                HumanStatus::Started,
                HumanStatus::Blocked,
                HumanStatus::Review,
            ])
        {
            return Err("--in-motion needs --status to include started, blocked, or review".into());
        }
    }
    Ok(())
}

/// Read `--assignee` for a filter: a name with or without `@`, where `you`, `me`, and your
/// configured name all mean the stored `you`.
fn assignee_filter(value: &str) -> Result<String, String> {
    let name = crate::cli::parser::parse_assignee(value)?;
    Ok(if crate::domain::is_owner_alias(&name) {
        crate::domain::OWNER.to_string()
    } else {
        name
    })
}

fn parse_group(value: &str) -> Result<GroupBy, String> {
    match value {
        "none" => Ok(GroupBy::None),
        "project" => Ok(GroupBy::Project),
        "thread" => Ok(GroupBy::Thread),
        "assignee" => Ok(GroupBy::Assignee),
        _ => Err(format!(
            "unknown --group {value}, expected none, project, thread, or assignee"
        )),
    }
}

fn parse_sort(value: &str) -> Result<SortBy, String> {
    match value {
        "recent" => Ok(SortBy::Recent),
        "project" => Ok(SortBy::Project),
        "thread" => Ok(SortBy::Thread),
        "title" => Ok(SortBy::Title),
        "assignee" => Ok(SortBy::Assignee),
        "due" => Ok(SortBy::Due),
        _ => Err(format!(
            "unknown --sort {value}, expected recent, project, thread, title, assignee, or due"
        )),
    }
}

/// Load tasks in the requested scope and view, ordered by their displayed status groups: one
/// result for a listing, or one per addressed task, in the order given.
pub fn run(input: ListInput, context: &InvocationContext) -> Result<Vec<ListResult>, ListError> {
    let input = input.on_own_task(context);
    let store = context.store(input.state_dir.clone());
    let domain = context.load(&store).map_err(ListError::Store)?;
    // Read-only from here: every row's `after` and `before` lookups share one index.
    domain.index();
    if !input.tasks.is_empty() {
        let titles = domain.project_titles();
        let names = ProjectNames::new(&titles);
        // Direct listings ignore cwd and filters, and include complete readable detail.
        return input
            .tasks
            .iter()
            .map(|address| {
                common::find_task(&domain, *address)
                    .map(|task| direct_result(task, &domain, &names))
                    .ok_or(ListError::UnknownTask(*address))
            })
            .collect();
    }
    let scope = resolve_scope(&input, &domain, context)?;
    let trash = || context.load_trash(&store);
    listing(&input, scope.as_ref(), &trash, &domain).map(|result| vec![result])
}

/// The tasks a parsed list input matches in `domain`, in listed order, each with its row:
/// the addressed tasks that exist and pass the row filters, or the scope's filtered rows. `scope` comes from
/// [`resolve_scope`].
pub(crate) fn matching_rows<'a>(
    input: &ListInput,
    scope: Option<&TaskScope>,
    store: &TaskStore,
    domain: &'a DomainState,
) -> Result<Vec<(&'a crate::domain::Task, ListRow)>, ListError> {
    domain.index();
    if !input.tasks.is_empty() {
        let filters = RowFilters::of(input);
        let titles = domain.project_titles();
        let names = ProjectNames::new(&titles);
        return Ok(input
            .tasks
            .iter()
            .filter_map(|address| common::find_task(domain, *address))
            .filter(|task| filters.admits(task, domain.tasks()))
            .map(|task| (task, row_for(task, domain, &names)))
            .collect());
    }
    let trash = || store.load_trash().map_err(|error| error.to_string());
    Ok(listing(input, scope, &trash, domain)?
        .rows
        .into_iter()
        .filter_map(|row| domain.get(row.id).map(|task| (task, row)))
        .collect())
}

/// The scope a listing reads: `None` for `--all`, else the project, the desk, or the
/// invocation's default scope. A `-p` name is resolved once, here.
pub(crate) fn resolve_scope(
    input: &ListInput,
    domain: &DomainState,
    context: &InvocationContext,
) -> Result<Option<TaskScope>, ListError> {
    Ok(match (input.all, input.project.as_deref()) {
        (true, _) => None,
        (false, Some(project)) => Some(TaskScope::Project {
            path: context
                .project(project, domain)
                .map_err(|error| ListError::UnknownProject(error.message(project)))?,
        }),
        (false, None) if input.global => Some(TaskScope::Global),
        (false, None) => Some(context.default_scope(domain)),
    })
}

fn direct_result(
    task: &crate::domain::Task,
    domain: &DomainState,
    names: &ProjectNames<'_>,
) -> ListResult {
    let view = if task.soft_deleted {
        ListView::Deleted
    } else if task.status == HumanStatus::Done {
        ListView::Done
    } else {
        ListView::Open
    };
    ListResult {
        rows: vec![row_for(task, domain, names)],
        view,
        include_scope: false,
        group: GroupBy::None,
        sort: SortBy::Recent,
        direct: Some(DirectTaskDetails {
            notes: task.notes.clone(),
            steps: crate::cli::steps::step_lines(&task.steps),
            artifacts: task.artifacts.clone(),
            dispatch: task.dispatch.clone(),
            block: task.block.clone(),
            past_blocks: task.past_blocks.clone(),
            history: task.history.clone(),
            trail: crate::activity::paper_trail(task),
        }),
    }
}

fn listing(
    input: &ListInput,
    scope: Option<&TaskScope>,
    trash: &dyn Fn() -> Result<Vec<TrashLine>, String>,
    domain: &DomainState,
) -> Result<ListResult, ListError> {
    let view = if input.deleted {
        ListView::Deleted
    } else if input.done {
        ListView::Done
    } else if input.archived {
        ListView::Archived
    } else {
        ListView::Open
    };
    let thread_filter = if input.no_thread {
        ThreadFilter::Without
    } else if let Some(thread) = input.thread.clone() {
        ThreadFilter::Named(thread)
    } else {
        ThreadFilter::All
    };
    let env = match input.env.as_deref() {
        Some(word) => Some(listed_environment(domain, word)?),
        None => None,
    };
    if view == ListView::Deleted {
        let mut result = deleted_rows(
            trash().map_err(ListError::Store)?,
            domain,
            scope,
            &thread_filter,
            input.assignee.as_deref(),
            env.as_ref(),
            input.all,
            &RowFilters::of(input),
        )?;
        paginate(&mut result.rows, input.offset, input.limit);
        return Ok(result);
    }
    let identities = PathIdentityCache::default();
    let archived_paths = domain.archived_projects();
    let archived = ArchivedProjects::new(&archived_paths);
    let filters = RowFilters::of(input);
    let mut tasks = domain
        .tasks()
        .iter()
        .filter(|task| !task.is_notice())
        .filter(|task| scope.is_none_or(|scope| in_scope(task, scope, &identities)))
        .filter(|task| thread_filter.admits(task))
        .filter(|task| {
            input
                .assignee
                .as_deref()
                .is_none_or(|assignee| task.assignee.as_deref() == Some(assignee))
        })
        .filter(|task| runs_on(domain, task, env.as_ref()))
        .filter(|task| match view {
            ListView::Open => {
                !task.soft_deleted
                    && if input.statuses.is_some() {
                        true
                    } else if input.open {
                        task.status == HumanStatus::Open
                    } else if input.ready {
                        task.status == HumanStatus::Ready
                    } else {
                        is_open(task.status)
                    }
                    && !archived.hides(task)
            }
            ListView::Done => {
                !task.soft_deleted && task.status == HumanStatus::Done && !archived.hides(task)
            }
            ListView::Deleted => task.soft_deleted,
            ListView::Archived => !task.soft_deleted && archived.hides(task),
        })
        .filter(|task| filters.admits(task, domain.tasks()))
        .map(|task| &**task)
        .collect::<Vec<_>>();
    // Same order as the board: status group, then the board's section order within it.
    tasks.sort_by(|a, b| {
        status_group_rank(a.status)
            .cmp(&status_group_rank(b.status))
            .then_with(|| crate::queue::cmp_within_status(a, b))
    });
    // Then the board's `g`/`s` inside each status, with the board's own functions.
    let (group, sort) = (
        input.group.unwrap_or_default(),
        input.sort.unwrap_or_default(),
    );
    let titles = domain.project_titles();
    let names = ProjectNames::new(&titles);
    let arrange = || {
        let mut arranged: Vec<(Option<String>, &crate::domain::Task)> = Vec::new();
        for status in tasks.chunk_by(|a, b| a.status == b.status) {
            for (label, rows) in arrange_rows(status.to_vec(), group, sort, &names) {
                arranged.extend(rows.into_iter().map(|task| (label.clone(), task)));
            }
        }
        if group == GroupBy::Project {
            distinguish_project_groups(&mut arranged, &names);
        }
        arranged
    };
    // Group labels name you as `[board] me` for the text listing; JSON keeps the stored
    // `@you` whatever the config says.
    let arranged = if input.output.format != ListFormat::Human {
        crate::domain::with_owner_name(None, arrange)
    } else {
        arrange()
    };
    let rows = arranged
        .into_iter()
        .map(|(group, task)| {
            let mut row = row_for(task, domain, &names);
            row.group = group;
            if view == ListView::Archived {
                // "archived" wins over "project archived".
                row.archived = Some(if task.archived {
                    "archived"
                } else {
                    "project archived"
                });
            }
            row
        })
        .collect::<Vec<_>>();
    let mut rows = rows;
    paginate(&mut rows, input.offset, input.limit);
    Ok(ListResult {
        rows,
        view,
        include_scope: input.all,
        group,
        sort,
        direct: None,
    })
}

/// The environment `--env` filters by. One that was unlinked is still found by its id while a
/// task runs on it, by its own setting, its project's, or its active dispatch.
fn listed_environment(domain: &DomainState, word: &str) -> Result<EnvId, ListError> {
    let mut matches = std::collections::BTreeSet::new();
    match domain.find_environment(word) {
        Ok(env) => {
            matches.insert(env);
        }
        Err(EnvironmentWordError::Ambiguous) => {
            return Err(ListError::UnknownEnvironment(
                common::ambiguous_environment(word),
            ));
        }
        Err(EnvironmentWordError::Unknown) => {}
    }
    if let Ok(id) = EnvId::parse(word) {
        if domain
            .tasks()
            .iter()
            .any(|task| runs_on(domain, task, Some(&id)))
        {
            matches.insert(id);
        }
    }
    match matches.len() {
        0 => Err(ListError::UnknownEnvironment(common::unknown_environment(
            word,
        ))),
        1 => Ok(matches.into_iter().next().expect("one match")),
        _ => Err(ListError::UnknownEnvironment(
            common::ambiguous_environment(word),
        )),
    }
}

fn runs_on(domain: &DomainState, task: &crate::domain::Task, env: Option<&EnvId>) -> bool {
    env.is_none_or(
        |env| matches!(domain.resolve_target_env(task), TargetEnv::Remote(on) if &on == env),
    )
}

/// Keep `limit` rows after skipping `offset`, in listed order.
fn paginate(rows: &mut Vec<ListRow>, offset: Option<usize>, limit: Option<usize>) {
    let offset = offset.unwrap_or(0).min(rows.len());
    rows.drain(..offset);
    if let Some(limit) = limit {
        rows.truncate(limit);
    }
}

/// `--deleted` listing: live soft-deleted tasks plus trash entries, deduped by id
/// with the live copy winning, ordered by `deleted_at` descending. Trash entries
/// render exactly like live rows and keep their `T<n>` number. Notices are skipped
/// in both places.
#[allow(clippy::too_many_arguments)]
fn deleted_rows(
    trash: Vec<TrashLine>,
    domain: &crate::domain::DomainState,
    scope: Option<&TaskScope>,
    thread_filter: &ThreadFilter,
    assignee: Option<&str>,
    env: Option<&EnvId>,
    include_scope: bool,
    filters: &RowFilters<'_>,
) -> Result<ListResult, ListError> {
    let identities = PathIdentityCache::default();
    let titles = domain.project_titles();
    let names = ProjectNames::new(&titles);
    let in_view = |task: &crate::domain::Task| {
        !task.is_notice()
            && scope.is_none_or(|scope| in_scope(task, scope, &identities))
            && thread_filter.admits(task)
            && assignee.is_none_or(|assignee| task.assignee.as_deref() == Some(assignee))
            && runs_on(domain, task, env)
            && filters.admits(task, domain.tasks())
    };
    let mut dated: Vec<(std::time::SystemTime, ListRow)> = domain
        .tasks()
        .iter()
        .filter(|task| task.soft_deleted && in_view(task))
        .map(|task| {
            (
                task.soft_deleted_at().unwrap_or(task.updated_at),
                row_for(task, domain, &names),
            )
        })
        .collect();
    let live_ids: std::collections::BTreeSet<Uuid> =
        domain.tasks().iter().map(|task| task.id).collect();
    for line in trash {
        // A task in both places is listed once, from the live copy.
        if live_ids.contains(&line.task.id) || !in_view(&line.task) {
            continue;
        }
        dated.push((line.deleted_at, row_for(&line.task, domain, &names)));
    }
    dated.sort_by(|(left, _), (right, _)| right.cmp(left));
    Ok(ListResult {
        rows: dated.into_iter().map(|(_, row)| row).collect(),
        view: ListView::Deleted,
        include_scope,
        group: GroupBy::None,
        sort: SortBy::Recent,
        direct: None,
    })
}

/// One listed row. `names` holds [`DomainState::project_titles`] and is shared by every row of
/// one listing, so a titled project's other spellings are looked up once.
pub(crate) fn row_for(
    task: &crate::domain::Task,
    domain: &DomainState,
    names: &ProjectNames<'_>,
) -> ListRow {
    let waiting = domain.waiting_on(task);
    ListRow {
        id: task.id,
        number: task
            .name()
            .expect("loaded tasks receive a name before CLI presentation"),
        title: task.title.clone(),
        status: task.status,
        project: match &task.scope {
            TaskScope::Global => None,
            TaskScope::Project { path } => Some(path.clone()),
        },
        project_title: match &task.scope {
            TaskScope::Global => None,
            TaskScope::Project { path } => names.title(path).map(str::to_string),
        },
        thread: task.thread.clone(),
        assignee: task.assignee.clone(),
        assignee_kind: task.assignee.as_ref().map(|_| task.assignee_kind.name()),
        base: task.base.clone(),
        env: common::env_name(domain, task),
        checkout: task.checkout,
        approval: domain
            .launch_approved(task.id)
            .map(|approved| if approved { "approved" } else { "needed" }),
        due: task.due.clone(),
        after: task
            .after
            .iter()
            .map(|number| AfterLink {
                name: TaskName::Number(*number),
                done: !waiting.contains(number),
                pending: false,
            })
            .chain(
                domain
                    .named_prerequisites(task)
                    .into_iter()
                    .map(|(id, name, waits)| AfterLink {
                        name,
                        done: !waits,
                        pending: domain.is_pending(id),
                    }),
            )
            .collect(),
        before: task
            .number
            .map_or_else(Vec::new, |number| domain.before(number)),
        steps_done: task.steps.iter().filter(|step| step.done).count(),
        steps_total: task.steps.len(),
        needs_you: crate::queue::is_needs_you(task, domain.tasks()),
        archived: None,
        blocked_why: task
            .block
            .as_ref()
            .filter(|_| task.status == HumanStatus::Blocked)
            .and_then(|block| block.why.clone()),
        record: task.block.clone(),
        group: None,
    }
}

fn is_open(status: HumanStatus) -> bool {
    matches!(
        status,
        HumanStatus::Open
            | HumanStatus::Ready
            | HumanStatus::Started
            | HumanStatus::Blocked
            | HumanStatus::Review
    )
}

/// Relabel `--group project` groups whose basenames collide with the shortest unique path
/// suffix, so two `wp-content` projects read as two groups. A titled project keeps its title.
/// Equivalent spellings of one project (`/tmp/x`, `/private/tmp/x`) share one group and so
/// one label.
fn distinguish_project_groups(
    arranged: &mut [(Option<String>, &crate::domain::Task)],
    names: &ProjectNames<'_>,
) {
    let identities = PathIdentityCache::default();
    // One representative spelling per project identity, the first one listed.
    let mut representatives: Vec<String> = Vec::new();
    let mut representative_of = |path: &str| -> String {
        match representatives
            .iter()
            .find(|known| identities.equivalent(known, path))
        {
            Some(known) => known.clone(),
            None => {
                representatives.push(path.to_string());
                path.to_string()
            }
        }
    };
    let keys = arranged
        .iter()
        .map(|(_, task)| match &task.scope {
            TaskScope::Project { path } => Some(representative_of(path)),
            TaskScope::Global => None,
        })
        .collect::<Vec<_>>();
    let labels = crate::scope::distinct_scope_labels(keys.iter().cloned(), |path| {
        names.title(path).map(str::to_string)
    });
    for ((label, _), key) in arranged.iter_mut().zip(&keys) {
        if key.is_some() {
            *label = labels.get(key).cloned();
        }
    }
}

fn status_group_rank(status: HumanStatus) -> u8 {
    match status {
        HumanStatus::Started => 0,
        HumanStatus::Ready => 1,
        HumanStatus::Open => 2,
        HumanStatus::Blocked => 3,
        HumanStatus::Review => 4,
        HumanStatus::Done => 5,
    }
}

/// Whether a task sits in a filter scope. Project paths match by directory identity, so
/// `/tmp/x` and `/private/tmp/x` (any symlink alias) list the same tasks.
fn in_scope(task: &crate::domain::Task, scope: &TaskScope, identities: &PathIdentityCache) -> bool {
    match (&task.scope, scope) {
        (TaskScope::Project { path }, TaskScope::Project { path: filter }) => {
            identities.equivalent(path, filter)
        }
        (task_scope, scope) => task_scope == scope,
    }
}

#[cfg(test)]
mod tests {
    use super::parse_since;
    use std::time::{Duration, UNIX_EPOCH};

    #[test]
    fn since_reads_times_days_and_ages() {
        let now = UNIX_EPOCH + Duration::from_secs(1_800_000_000);
        let at = |secs: u64| UNIX_EPOCH + Duration::from_secs(secs);
        assert_eq!(parse_since("1970-01-01", now), Ok(at(0)));
        assert_eq!(parse_since("2026-12-01", now), Ok(at(1_796_083_200)));
        assert_eq!(
            parse_since("2026-12-01T09:30:00Z", now),
            Ok(at(1_796_083_200 + 9 * 3_600 + 30 * 60))
        );
        assert_eq!(
            parse_since("2026-12-01T10:30:00+01:00", now),
            Ok(at(1_796_083_200 + 9 * 3_600 + 30 * 60))
        );
        assert_eq!(
            parse_since("2026-12-01T09:30:00.5Z", now),
            Ok(at(1_796_083_200 + 9 * 3_600 + 30 * 60) + Duration::from_millis(500))
        );
        assert_eq!(parse_since("30m", now), Ok(at(1_800_000_000 - 1_800)));
        assert_eq!(parse_since("24h", now), Ok(at(1_800_000_000 - 86_400)));
        assert_eq!(parse_since("7d", now), Ok(at(1_800_000_000 - 7 * 86_400)));
        for refused in [
            "",
            "d",
            "7x",
            "-7d",
            "2026-02-30",
            "2026-12-01T25:00:00Z",
            "soon",
        ] {
            assert!(parse_since(refused, now).is_err(), "{refused}");
        }
    }

    /// A listing asks the disk about each project path once, however many tasks carry it: the
    /// archived check, the titles, the scope filter and the groups each keep their answers.
    #[test]
    fn a_listing_looks_each_project_path_up_once() {
        use super::*;
        use crate::domain::ProvenanceOrigin;
        static SEQ: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);
        let root = std::env::temp_dir().join(format!(
            "tsk-list-lookups-{}-{}",
            std::process::id(),
            SEQ.fetch_add(1, std::sync::atomic::Ordering::Relaxed)
        ));
        let projects: Vec<String> = ["live", "titled", "filed-a", "filed-b"]
            .iter()
            .map(|name| {
                let path = root.join(name);
                std::fs::create_dir_all(&path).expect("project directory");
                path.to_string_lossy().into_owned()
            })
            .collect();
        let mut domain = DomainState::new();
        for index in 0..80 {
            let path = projects[index % projects.len()].clone();
            domain
                .create(
                    format!("task {index}"),
                    None,
                    TaskScope::Project { path },
                    ProvenanceOrigin::Manual,
                    None,
                )
                .expect("create");
        }
        domain
            .set_project_title(&projects[1], "Titled")
            .expect("title");
        for filed in &projects[2..] {
            domain.archive_project(filed).expect("archive");
        }
        let state = root.join("state");
        TaskStore::new(state.clone()).save(&domain).expect("save");

        for (view, rows) in [(vec!["--all"], 40), (vec!["--all", "--archived"], 40)] {
            let args: Vec<String> = ["tsk", "list"]
                .iter()
                .chain(&view)
                .map(|arg| (*arg).to_string())
                .collect();
            let mut input = parse(&args).expect("parse");
            input.state_dir = Some(state.clone());
            let before = crate::scope::disk_lookups();
            let listed = run(input, &InvocationContext::of("you")).expect("list");
            let lookups = crate::scope::disk_lookups() - before;
            assert_eq!(listed[0].rows.len(), rows, "{view:?}");
            // Four projects, each asked for at most once by the archived check and the titles.
            assert!(lookups <= 8, "{view:?}: {lookups} lookups for 80 tasks");
        }
        let _ = std::fs::remove_dir_all(root);
    }
}
