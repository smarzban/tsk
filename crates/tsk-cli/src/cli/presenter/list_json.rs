//! JSON serializers and field validation for `tsk list` and `tsk watch`.

use crate::cli::list::{ListOutput, ListResult};
use crate::cli::steps::StepLine;
use crate::domain::{CheckoutMode, HumanStatus, TaskName};

/// The keys a filtered `--json` row can carry, for `--fields`.
pub(super) const ROW_FIELDS: &[&str] = &[
    "after",
    "approval",
    "archived",
    "assignee",
    "assignee_kind",
    "base",
    "before",
    "block",
    "checkout",
    "due",
    "env",
    "group",
    "handle",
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
pub(super) const DIRECT_FIELDS: &[&str] = &[
    "activity",
    "activity_count",
    "after",
    "approval",
    "artifacts",
    "assignee",
    "assignee_kind",
    "base",
    "before",
    "block",
    "checkout",
    "dispatch",
    "due",
    "env",
    "handle",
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

/// The keys `--fields` can pick inside a row's object, as `block.why`. One level only.
pub(super) const NESTED_FIELDS: [(&str, &[&str]); 4] = [
    (
        "block",
        &[
            "answered", "at", "by", "edited", "needs", "on", "options", "replies", "why",
        ],
    ),
    (
        "review",
        &[
            "answered", "at", "by", "checks", "done", "edited", "feedback", "next", "on", "round",
        ],
    ),
    (
        "last_closed",
        &[
            "answered",
            "at",
            "by",
            "checks",
            "closed_at",
            "closed_by",
            "done",
            "edited",
            "feedback",
            "kind",
            "needs",
            "next",
            "on",
            "options",
            "replies",
            "resolution",
            "round",
            "why",
        ],
    ),
    (
        "dispatch",
        &[
            "argv",
            "at",
            "base",
            "base_commit",
            "base_ref",
            "base_remote",
            "branch",
            "cleaned",
            "herdr_workspace_id",
            "host",
            "session",
            "worktree",
        ],
    ),
];

/// Refuse a `--fields` name the output cannot carry: a key outside `valid`, or one its object
/// does not have.
fn check_fields(fields: &[String], valid: &[&str]) -> Result<(), String> {
    for field in fields {
        let (key, inner) = match field.split_once('.') {
            Some((key, inner)) => (key, Some(inner)),
            None => (field.as_str(), None),
        };
        if !valid.contains(&key) {
            return Err(format!(
                "unknown --fields {field}, expected some of {}",
                valid.join(", ")
            ));
        }
        let Some(inner) = inner else {
            continue;
        };
        let Some((_, keys)) = NESTED_FIELDS.iter().find(|(parent, _)| *parent == key) else {
            return Err(format!(
                "unknown --fields {field}: {key} has no keys to pick from"
            ));
        };
        if !keys.contains(&inner) {
            return Err(format!(
                "unknown --fields {field}, {key} has {}",
                keys.join(", ")
            ));
        }
    }
    Ok(())
}

/// Keep only the `--fields` keys of a row: a key whole, or some keys inside it (`block.why`). An
/// object left with none of them goes too.
pub(super) fn keep_fields(value: &mut serde_json::Value, fields: &[String]) {
    let Some(object) = value.as_object_mut() else {
        return;
    };
    object.retain(|key, child| {
        if fields.iter().any(|field| field == key) {
            return true;
        }
        let Some(child) = child.as_object_mut() else {
            return false;
        };
        child.retain(|inner, _| {
            fields
                .iter()
                .any(|field| field.split_once('.') == Some((key.as_str(), inner.as_str())))
        });
        !child.is_empty()
    });
}

/// `tsk list --json`: the default schema unless `--compact`, `--fields` or `--include` asks
/// for less or more. A `--fields` name the output cannot carry is a usage error.
pub(super) fn list_agent_json(
    results: &[ListResult],
    output: &ListOutput,
) -> Result<String, String> {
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
        check_fields(fields, valid)?;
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
            keep_fields(value, fields);
        }
    }
    Ok(format!("{}\n", serde_json::Value::Array(values)))
}

/// Under `--compact`, drop `assignee_kind` unless it disambiguates a named person from an
/// agent profile (no extra bytes on agent, `you`, or unassigned rows).
fn drop_compact_assignee_kind(object: &mut serde_json::Map<String, serde_json::Value>) {
    let named_person = object
        .get("assignee_kind")
        .and_then(serde_json::Value::as_str)
        == Some("person")
        && object
            .get("assignee")
            .and_then(serde_json::Value::as_str)
            .is_some_and(|name| name != crate::domain::OWNER);
    if !named_person {
        object.remove("assignee_kind");
    }
}

/// Under `--compact`, an open block or review says `answered` and `edited` only when they are
/// true. So does every closed one.
fn drop_false_marks(object: &mut serde_json::Map<String, serde_json::Value>) {
    let strip = |record: &mut serde_json::Value| {
        if let Some(record) = record.as_object_mut() {
            for mark in ["answered", "edited"] {
                if record.get(mark) == Some(&serde_json::Value::Bool(false)) {
                    record.remove(mark);
                }
            }
        }
    };
    for key in ["block", "review", "last_closed"] {
        object.get_mut(key).into_iter().for_each(strip);
    }
    for key in ["past_blocks", "past_reviews"] {
        if let Some(serde_json::Value::Array(records)) = object.get_mut(key) {
            records.iter_mut().for_each(strip);
        }
    }
}

/// `--compact` on a filtered row: no UUID, no `assignee_kind` (except for a named person other
/// than `you`), no step counts on a task without steps, no `answered` or `edited` that is false,
/// and no null or empty value at any depth.
pub(super) fn compact_row(value: &mut serde_json::Value) {
    let Some(object) = value.as_object_mut() else {
        return;
    };
    object.remove("id");
    drop_compact_assignee_kind(object);
    drop_false_marks(object);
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

/// What `--compact` leaves of a dispatch: where the agent works. The rest is for cleanup, and
/// `herdr_workspace_id` repeats `session`.
const COMPACT_DISPATCH: [&str; 6] = ["base", "branch", "cleaned", "host", "session", "worktree"];

/// What `--compact` leaves out of `last_closed`: who a record that is over waited on, when it
/// was asked, and when and by whom it was closed.
const LAST_CLOSED_BOOKKEEPING: [&str; 6] =
    ["answered", "at", "closed_at", "closed_by", "edited", "on"];

/// Remove null values and empty arrays from every object, depth first.
pub(super) fn drop_empty(value: &mut serde_json::Value) {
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

/// A task in full under `--compact` and `--include`. `--compact` leaves out ids, most of the
/// dispatch, past records and activity, and counts the records and entries it left out;
/// `--include` brings parts back.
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
    drop_compact_assignee_kind(object);
    if object
        .get("steps_total")
        .and_then(serde_json::Value::as_u64)
        == Some(0)
    {
        object.remove("steps_total");
        object.remove("steps_done");
    }
    if let Some(dispatch) = object
        .get_mut("dispatch")
        .and_then(|value| value.as_object_mut())
    {
        dispatch.retain(|key, _| match key.as_str() {
            "argv" => include.argv,
            key => include.dispatch || COMPACT_DISPATCH.contains(&key),
        });
    }
    if let Some(closed) = object
        .get_mut("last_closed")
        .and_then(|value| value.as_object_mut())
    {
        closed.retain(|key, _| !LAST_CLOSED_BOOKKEEPING.contains(&key.as_str()));
    }
    drop_false_marks(object);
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
pub(super) fn last_closed_json(past: &[crate::domain::Block]) -> Option<serde_json::Value> {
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
pub(super) struct DispatchJson<'a> {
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

/// One artifact, with its label and round always spelled out.
#[derive(serde::Serialize)]
pub(super) struct ArtifactJson<'a> {
    target: &'a str,
    label: Option<&'a str>,
    by: &'a str,
    /// The review round it came with, `0` outside a review.
    round: u32,
    #[serde(with = "crate::domain::time_serde")]
    at: std::time::SystemTime,
}

impl<'a> From<&'a crate::domain::Artifact> for ArtifactJson<'a> {
    fn from(artifact: &'a crate::domain::Artifact) -> Self {
        Self {
            target: &artifact.target,
            label: artifact.label.as_deref(),
            by: &artifact.by,
            round: artifact.round,
            at: artifact.at,
        }
    }
}

/// A directly addressed task: its complete readable content in a stable field order.
#[derive(serde::Serialize)]
struct DirectRow<'a> {
    id: uuid::Uuid,
    #[serde(flatten)]
    number: TaskName,
    project: &'a Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    project_title: &'a Option<String>,
    status: HumanStatus,
    title: &'a str,
    notes: &'a Option<String>,
    steps: &'a [StepLine],
    steps_done: usize,
    steps_total: usize,
    artifacts: Vec<ArtifactJson<'a>>,
    assignee: &'a Option<String>,
    assignee_kind: Option<&'static str>,
    base: &'a Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    env: &'a Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    checkout: Option<CheckoutMode>,
    #[serde(skip_serializing_if = "Option::is_none")]
    approval: Option<&'static str>,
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
        artifacts: direct.artifacts.iter().map(ArtifactJson::from).collect(),
        assignee: &row.assignee,
        assignee_kind: row.assignee_kind,
        base: &row.base,
        env: &row.env,
        checkout: row.checkout,
        approval: row.approval,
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
pub(super) fn list_json(result: &ListResult) -> String {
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
pub(super) struct BlockJson<'a> {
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
pub(super) struct ReviewJson<'a> {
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

pub(super) fn reply_json(block: &crate::domain::Block) -> Vec<ReplyJson<'_>> {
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
pub(super) struct ReplyJson<'a> {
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

/// `--fields` for a watch: a filtered row's keys. `change` is always printed.
pub(crate) fn check_watch_fields(fields: &[String]) -> Result<(), String> {
    let row: Vec<String> = fields
        .iter()
        .filter(|field| *field != "change")
        .cloned()
        .collect();
    check_fields(&row, ROW_FIELDS)
}
