//! `tsk watch`: wait until the tasks a list filter matches change, then print what changed.
//!
//! A watch reads the store once for its baseline, then checks the live document's
//! [`StoreSignature`] (a `stat`, no parse) on a short timer. Only a new signature pays for a
//! load and a diff, and only a change to a matching task ends the watch.

use std::collections::BTreeMap;
use std::time::{Duration, Instant};

use uuid::Uuid;

use crate::cli::context::InvocationContext;
use crate::cli::home::{Failure, HomeSession};
use crate::cli::list::{self, ListError, ListInput};
use crate::cli::{args, common};
use crate::domain::{DomainState, HumanStatus, Task, TaskScope};
use crate::scope::parse_remote_project_key;
use crate::store::{StoreSignature, TaskStore};

/// The default `--timeout`: under the five-minute prompt cache, so an agent that waits on a
/// watch wakes before its cached context expires.
pub const DEFAULT_TIMEOUT_SECS: u64 = 240;
/// The longest `--timeout`: one hour.
pub const MAX_TIMEOUT_SECS: u64 = 3_600;
/// The longest `--interval-ms`.
pub const MAX_INTERVAL_MS: u64 = 1_000;
/// The first check after a quiet start or a store change; the wait doubles up to
/// [`MAX_INTERVAL_MS`] while the store stays quiet.
const FIRST_INTERVAL_MS: u64 = 100;

/// The list flags a watch does not take: they shape a listing, not a set of tasks.
const LIST_ONLY_FLAGS: [&str; 10] = [
    "--count",
    "--summary",
    "--format",
    "--limit",
    "--offset",
    "--group",
    "--sort",
    "--include",
    "--deleted",
    "--since",
];

/// Parsed `watch` input.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct WatchInput {
    /// The task set, read as `tsk list` reads it, and the JSON output flags.
    pub list: ListInput,
    pub help: bool,
    /// `--immediate`: tasks already matching end the watch at once.
    pub immediate: bool,
    pub timeout: Duration,
    /// `--interval-ms`: a fixed time between checks instead of the quiet backoff.
    pub interval: Option<Duration>,
}

/// Parse `tsk watch` arguments, including argv0 and the `watch` subcommand.
pub fn parse(args: &[String]) -> Result<WatchInput, String> {
    let mut cursor = args::ArgCursor::for_verb(args, "watch")?;
    let mut rest: Vec<String> = args[..2].to_vec();
    let (mut once, mut immediate) = (false, false);
    let (mut timeout, mut interval) = (None, None);
    while let Some(arg) = cursor.peek() {
        let name = match arg.split_once('=') {
            Some((name, _)) if name.starts_with("--") => name,
            _ => arg,
        };
        if let Some(flag) = LIST_ONLY_FLAGS.iter().find(|flag| **flag == name) {
            return Err(format!("watch does not take {flag}"));
        }
        if arg == "--once" {
            once = true;
            cursor.advance();
        } else if arg == "--immediate" {
            immediate = true;
            cursor.advance();
        } else if let Some(value) = cursor.take_value_flag("--timeout")? {
            if timeout.replace(parse_timeout(&value)?).is_some() {
                return Err("--timeout given more than once".into());
            }
        } else if let Some(value) = cursor.take_value_flag("--interval-ms")? {
            if interval.replace(parse_interval(&value)?).is_some() {
                return Err("--interval-ms given more than once".into());
            }
        } else {
            rest.push(arg.to_owned());
            cursor.advance();
        }
    }
    let list = list::parse_verb(&rest, "watch", true)?;
    let input = WatchInput {
        help: list.help,
        list,
        immediate,
        timeout: timeout.unwrap_or(Duration::from_secs(DEFAULT_TIMEOUT_SECS)),
        interval,
    };
    if input.help {
        return Ok(input);
    }
    if !once {
        return Err("--once is required: watch prints one change, then exits".into());
    }
    let row_filter = input.list.statuses.is_some()
        || input.list.needs_you
        || input.list.in_motion
        || input.list.on.is_some()
        || input.list.search.is_some();
    // Addressed tasks always match without a filter, so `--immediate` would always fire.
    if input.immediate && !input.list.tasks.is_empty() && !row_filter {
        return Err(
            "--immediate with a task operand needs --status, --needs-you, --in-motion, --on, or --search"
                .into(),
        );
    }
    if let Some(fields) = &input.list.output.fields {
        crate::cli::presenter::check_watch_fields(fields)?;
    }
    Ok(input)
}

fn parse_timeout(value: &str) -> Result<Duration, String> {
    value
        .parse::<u64>()
        .ok()
        .filter(|secs| *secs <= MAX_TIMEOUT_SECS)
        .map(Duration::from_secs)
        .ok_or_else(|| {
            format!(
                "invalid --timeout {value}, expected whole seconds from 0 to {MAX_TIMEOUT_SECS}"
            )
        })
}

fn parse_interval(value: &str) -> Result<Duration, String> {
    value
        .parse::<u64>()
        .ok()
        .filter(|ms| (1..=MAX_INTERVAL_MS).contains(ms))
        .map(Duration::from_millis)
        .ok_or_else(|| format!("invalid --interval-ms {value}, expected 1 to {MAX_INTERVAL_MS}"))
}

/// How a task's place in the watched set moved.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ChangeKind {
    /// It started matching.
    Added,
    /// It still matches, and it or its row changed.
    Changed,
    /// It stopped matching, or left the store.
    Removed,
    /// It already matched when an `--immediate` watch started.
    Matched,
}

impl ChangeKind {
    pub fn name(self) -> &'static str {
        match self {
            Self::Added => "added",
            Self::Changed => "changed",
            Self::Removed => "removed",
            Self::Matched => "matched",
        }
    }
}

/// One task in an event, with its row as `tsk list --json` prints it.
#[derive(Debug, Clone, PartialEq)]
pub struct Change {
    pub kind: ChangeKind,
    pub number: u64,
    pub status: HumanStatus,
    pub title: String,
    /// The full row; output flags shape it when printed.
    pub row: serde_json::Value,
}

/// What ended a watch.
#[derive(Debug, Clone, PartialEq)]
pub enum WatchEvent {
    /// Matching tasks were added, changed, or removed.
    Changed(Vec<Change>),
    /// `--immediate`, and these tasks already matched.
    Matched(Vec<Change>),
    /// Nothing matching changed before the timeout.
    Timeout,
}

/// One watched task as last seen: the stored task and its row, so a change to either (a
/// prerequisite going done changes the row alone) counts.
#[derive(Debug, Clone)]
struct Seen {
    task: Task,
    change: Change,
}

/// A watch with its baseline taken. [`Watcher::start`] reads the store and refuses a bad
/// task, project, or store before any wait; [`Watcher::wait`] blocks.
pub struct Watcher {
    input: ListInput,
    scope: Option<TaskScope>,
    store: TaskStore,
    signature: Option<StoreSignature>,
    baseline: BTreeMap<Uuid, Seen>,
    immediate: bool,
    timeout: Duration,
    interval: Option<Duration>,
}

impl Watcher {
    /// Read the store and record the matching tasks as they are now.
    pub fn start(input: WatchInput, context: &InvocationContext) -> Result<Self, ListError> {
        let store = context.store(input.list.state_dir.clone());
        // Stat before the load: a save between the two shows as a new signature next check.
        let signature = match context.home_session() {
            Some(_) => None,
            None => store.state_signature(),
        };
        let domain = context.load(&store).map_err(ListError::Store)?;
        if let Some(missing) = input
            .list
            .tasks
            .iter()
            .find(|address| common::find_task(&domain, **address).is_none())
        {
            return Err(ListError::UnknownTask(*missing));
        }
        let scope = list::resolve_scope(&input.list, &domain, context)?;
        let baseline = snapshot(&input.list, scope.as_ref(), &store, &domain)?;
        Ok(Self {
            input: input.list,
            scope,
            store,
            signature,
            baseline,
            immediate: input.immediate,
            timeout: input.timeout,
            interval: input.interval,
        })
    }

    /// Wait for a change to a matching task, or the timeout. With `--immediate`, tasks that
    /// already match end the wait at once.
    pub fn wait(mut self) -> Result<WatchEvent, ListError> {
        if let Some(matched) = self.matched() {
            return Ok(matched);
        }
        let deadline = Instant::now() + self.timeout;
        let first = self
            .interval
            .unwrap_or(Duration::from_millis(FIRST_INTERVAL_MS));
        let ceiling = self
            .interval
            .unwrap_or(Duration::from_millis(MAX_INTERVAL_MS));
        let mut delay = first;
        // A load that failed is retried on every check; it is the result only if it is
        // still failing at the deadline.
        let mut failed: Option<ListError> = None;
        loop {
            let now = Instant::now();
            if now >= deadline {
                return failed.map_or(Ok(WatchEvent::Timeout), Err);
            }
            std::thread::sleep(delay.min(deadline - now));
            let signature = self.store.state_signature();
            if signature == self.signature && failed.is_none() {
                delay = (delay * 2).min(ceiling);
                continue;
            }
            delay = first;
            let current = self
                .store
                .load()
                .map_err(|error| ListError::Store(error.to_string()))
                .and_then(|domain| {
                    let seen = snapshot(&self.input, self.scope.as_ref(), &self.store, &domain)?;
                    let changes = diff(&self.baseline, &seen, &domain);
                    Ok((seen, changes))
                });
            match current {
                Ok((seen, changes)) => {
                    failed = None;
                    self.signature = signature;
                    self.baseline = seen;
                    if !changes.is_empty() {
                        return Ok(WatchEvent::Changed(changes));
                    }
                }
                Err(error) => failed = Some(error),
            }
        }
    }
}

impl Watcher {
    /// What an `--immediate` watch says at once.
    fn matched(&self) -> Option<WatchEvent> {
        if !self.immediate || self.baseline.is_empty() {
            return None;
        }
        let matched = self.baseline.values().map(|seen| Change {
            kind: ChangeKind::Matched,
            ..seen.change.clone()
        });
        let mut matched: Vec<Change> = matched.collect();
        matched.sort_by_key(|change| change.number);
        Some(WatchEvent::Matched(matched))
    }

    /// [`Self::wait`] on the board of Home, which says when that changes. Out of reach, it is
    /// looked for until the timeout.
    pub(crate) fn wait_at(
        mut self,
        home: &HomeSession,
        context: &InvocationContext,
    ) -> Result<WatchEvent, ListError> {
        if let Some(matched) = self.matched() {
            return Ok(matched);
        }
        let deadline = Instant::now() + self.timeout;
        let mut away = None;
        loop {
            let before = home.state();
            match home.wait_for_change(deadline) {
                Ok(false) => return Ok(WatchEvent::Timeout),
                Ok(true) => {
                    let board = home.state();
                    self.find_project(&before, &board, context)?;
                    let seen = snapshot(&self.input, self.scope.as_ref(), &self.store, &board)?;
                    let changes = diff(&self.baseline, &seen, &board);
                    self.baseline = seen;
                    if !changes.is_empty() {
                        return Ok(WatchEvent::Changed(changes));
                    }
                }
                Err(failure) if !failure.may_pass() => {
                    return Err(ListError::Store(home.fail(failure)));
                }
                Err(failure) if Instant::now() >= deadline => {
                    let cut_short = matches!(failure, Failure::Unanswered(_));
                    return match away {
                        Some(away) => Err(ListError::Store(home.fail(away))),
                        // Home was there until then, and the time was up before its answer.
                        None if cut_short => Ok(WatchEvent::Timeout),
                        None => Err(ListError::Store(home.fail(failure))),
                    };
                }
                Err(failure) => away = Some(failure),
            }
        }
    }

    /// Watch the project of the directory that this was started for, once `board` has one. Until
    /// then no task can be in it.
    fn find_project(
        &mut self,
        before: &DomainState,
        board: &DomainState,
        context: &InvocationContext,
    ) -> Result<(), ListError> {
        let unknown = |scope: &TaskScope| match scope {
            TaskScope::Project { path } => parse_remote_project_key(path).is_some(),
            TaskScope::Global => false,
        };
        if !self.scope.as_ref().is_some_and(unknown) {
            return Ok(());
        }
        // A project that was named and has another name by now is still the one to watch.
        let now = list::resolve_scope(&self.input, board, context);
        if let Some(now) = now.ok().filter(|now| *now != self.scope) {
            self.scope = now;
            // What the project had before is no news.
            self.baseline = snapshot(&self.input, self.scope.as_ref(), &self.store, before)?;
        }
        Ok(())
    }
}

/// The matching tasks in `domain`, by id.
fn snapshot(
    input: &ListInput,
    scope: Option<&TaskScope>,
    store: &TaskStore,
    domain: &DomainState,
) -> Result<BTreeMap<Uuid, Seen>, ListError> {
    Ok(list::matching_rows(input, scope, store, domain)?
        .into_iter()
        .map(|(task, row)| (task.id, seen(task, &row, ChangeKind::Changed)))
        .collect())
}

fn seen(task: &Task, row: &list::ListRow, kind: ChangeKind) -> Seen {
    Seen {
        task: task.clone(),
        change: Change {
            kind,
            number: row.number,
            status: row.status,
            title: row.title.clone(),
            row: crate::cli::presenter::list_row_value(row),
        },
    }
}

/// What moved between two snapshots, by task number. A task that left the set reads as it
/// is now when it is still in the store, else as it was last seen.
fn diff(
    before: &BTreeMap<Uuid, Seen>,
    after: &BTreeMap<Uuid, Seen>,
    domain: &DomainState,
) -> Vec<Change> {
    let titles = domain.project_titles();
    let names = crate::scope::ProjectNames::new(&titles);
    let mut changes: Vec<Change> = Vec::new();
    for (id, now) in after {
        let kind = match before.get(id) {
            None => ChangeKind::Added,
            Some(was) if was.task != now.task || was.change.row != now.change.row => {
                ChangeKind::Changed
            }
            Some(_) => continue,
        };
        changes.push(Change {
            kind,
            ..now.change.clone()
        });
    }
    for (id, was) in before {
        if after.contains_key(id) {
            continue;
        }
        let current = domain
            .tasks()
            .iter()
            .find(|task| task.id == *id && task.number.is_some())
            .map(|task| {
                seen(
                    task,
                    &list::row_for(task, domain, &names),
                    ChangeKind::Removed,
                )
                .change
            });
        changes.push(current.unwrap_or_else(|| Change {
            kind: ChangeKind::Removed,
            ..was.change.clone()
        }));
    }
    changes.sort_by_key(|change| change.number);
    changes
}
