//! Task row formatting, live/wait/step/status lines, and dependency peeks.

use std::sync::Arc;
use std::time::SystemTime;

use ratatui_core::text::{Line, Span};
use uuid::Uuid;

use crate::domain::{HumanStatus, Task, TaskName};
use crate::ui::tier::TierGeometry;
use crate::ui::{display_width, present_line};

use super::primitives::bound_line;
use super::{format_age, style_bold, style_dim, style_plain};

/// Logical content for one task row.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct TaskRowPaint<'a> {
    pub glyph: &'a str,
    /// Presentation-only task identifier, for example `T30`. Drafts have none.
    pub identifier: Option<&'a str>,
    pub title: &'a str,
    pub selected: bool,
    /// Whether this task belongs to the session-only bulk selection.
    pub marked: bool,
    /// Bold the title when unselected (e.g. attention emphasis).
    pub title_bold: bool,
    /// Dim every span (the archived group's rows). Glyph and identifier are kept.
    pub dim: bool,
}

/// One painted task-row line plus the title-content cells a text selection may copy.
pub struct TaskRowLine {
    pub line: Line<'static>,
    pub content_x: u16,
    pub content_width: u16,
    /// The leading identifier's exact cells, on the first line only.
    pub identifier: Option<(u16, u16)>,
}

/// Paint one task as ONE OR MORE list lines. Persisted tasks lead with a dim,
/// presentation-only identifier; wrapped title continuations align under the title text.
/// A row with a live line or an open peek under it (`live_gutter`) carries a dim `│` on each
/// continuation in the `└` column, inside the indent, so the title wraps as before.
pub fn paint_task_row_lines(
    row: &TaskRowPaint<'_>,
    geo: &TierGeometry,
    leading_indent: usize,
    live_gutter: bool,
) -> Vec<TaskRowLine> {
    paint_labelled_task_row_lines(row, geo, leading_indent, live_gutter, None)
}

/// [`paint_task_row_lines`] with an optional dim `#thread · project` label, painted at
/// every width and never truncated. It flows two cells after the title's last word on
/// the title's last line, or starts the next line at the title's indent when it does not
/// fit there, wrapping like the title. `live_gutter` as for [`paint_task_row_lines`]: every
/// continuation, label lines included, carries the dim `│`.
pub fn paint_labelled_task_row_lines(
    row: &TaskRowPaint<'_>,
    geo: &TierGeometry,
    leading_indent: usize,
    live_gutter: bool,
    label: Option<&str>,
) -> Vec<TaskRowLine> {
    let cells = task_row_cells(row.glyph, row.identifier, geo, leading_indent);
    let TaskRowCells {
        row_w,
        prefix_cells,
        identifier_width,
        identifier_gap,
        title_x,
        room,
    } = cells;
    let layout = labelled_row_layout(cells, row.title, label);
    let head_content_x = u16::try_from(prefix_cells).unwrap_or(u16::MAX);
    let head_content_width = u16::try_from(identifier_width + identifier_gap + room)
        .unwrap_or(u16::MAX)
        .max(1);
    let title_content_x = u16::try_from(title_x).unwrap_or(u16::MAX);
    let title_content_width = u16::try_from(room).unwrap_or(1).max(1);
    let identifier = row.identifier.map(|_| {
        (
            head_content_x,
            u16::try_from(identifier_width).unwrap_or(u16::MAX),
        )
    });
    let segments = &layout.segments;

    let mut lines = Vec::with_capacity(segments.len() + 1);
    let head = TaskRowPaint {
        title: &segments[0],
        ..*row
    };
    let mut title_geo = *geo;
    title_geo.row_width = row_w as u16;
    lines.push(TaskRowLine {
        line: paint_task_row_with_indent(&head, &title_geo, leading_indent, None),
        content_x: head_content_x,
        content_width: head_content_width,
        identifier,
    });
    let indent = " ".repeat(title_x);
    let continuation_style = if row.dim {
        style_dim()
    } else if row.title_bold {
        style_bold()
    } else {
        style_plain()
    };
    // The gutter takes indent cells only: the title column never moves.
    let gutter_cells = LIVE_GUTTER_INDENT.len() + 1;
    let gutter =
        (live_gutter && title_x > gutter_cells).then(|| " ".repeat(title_x - gutter_cells));
    for segment in segments.iter().skip(1) {
        let line = match &gutter {
            Some(pad) => Line::from(vec![
                Span::styled(LIVE_GUTTER_INDENT, style_plain()),
                Span::styled("│", style_dim()),
                Span::styled(format!("{pad}{segment}"), continuation_style),
            ]),
            None => Line::from(Span::styled(
                format!("{indent}{segment}"),
                continuation_style,
            )),
        };
        lines.push(TaskRowLine {
            line: bound_line(line, row_w),
            content_x: title_content_x,
            content_width: title_content_width,
            identifier: None,
        });
    }
    let Some(label) = layout.label.as_deref() else {
        return lines;
    };
    let parts: Vec<String> = if layout.label_fits {
        if let Some(last) = lines.last_mut() {
            let mut spans = last.line.spans.clone();
            // Drop the head line's right-edge leader so the label sits right
            // after the title instead of overflowing the row.
            while spans
                .last()
                .is_some_and(|span| span.content.trim().is_empty())
            {
                spans.pop();
            }
            spans.push(Span::styled(format!("  {label}"), style_dim()));
            last.line = bound_line(Line::from(spans), row_w);
        }
        Vec::new()
    } else {
        crate::ui::edit::wrap_text_lines(label, room)
            .into_iter()
            .map(|part| part.into_owned())
            .collect()
    };
    for part in parts {
        let line = match &gutter {
            Some(pad) => Line::from(vec![
                Span::styled(LIVE_GUTTER_INDENT, style_plain()),
                Span::styled("│", style_dim()),
                Span::styled(format!("{pad}{part}"), style_dim()),
            ]),
            None => Line::from(Span::styled(format!("{indent}{part}"), style_dim())),
        };
        lines.push(TaskRowLine {
            line: bound_line(line, row_w),
            content_x: title_content_x,
            content_width: title_content_width,
            identifier: None,
        });
    }
    lines
}

/// Where a full-width task row's title starts and how many cells it wraps in.
#[derive(Debug, Clone, Copy)]
pub(super) struct TaskRowCells {
    row_w: usize,
    prefix_cells: usize,
    identifier_width: usize,
    identifier_gap: usize,
    title_x: usize,
    room: usize,
}

pub(super) fn task_row_cells(
    glyph: &str,
    identifier: Option<&str>,
    geo: &TierGeometry,
    leading_indent: usize,
) -> TaskRowCells {
    let row_w = geo.row_width.saturating_sub(2) as usize;
    let glyph_cells = display_width(&crate::ui::terminal_text(glyph));
    let prefix_cells = leading_indent + 2 + glyph_cells + 1;
    let identifier_width = identifier.map(display_width).unwrap_or(0);
    let identifier_gap = usize::from(identifier_width > 0);
    let title_x = prefix_cells.saturating_add(identifier_width + identifier_gap);
    let room = row_w.saturating_sub(title_x).max(1);
    TaskRowCells {
        row_w,
        prefix_cells,
        identifier_width,
        identifier_gap,
        title_x,
        room,
    }
}

/// A task row's wrapped title and where its label goes: after the title's last line when it
/// fits there, else on lines of its own wrapped in the same room. Painting and counting
/// both read this, so a counted row always paints to the same number of lines.
pub(super) struct RowLayout<'t> {
    pub(super) segments: Vec<std::borrow::Cow<'t, str>>,
    pub(super) label: Option<String>,
    pub(super) label_fits: bool,
    pub(super) room: usize,
}

impl RowLayout<'_> {
    pub(super) fn row_count(&self) -> usize {
        let label_rows = match self.label.as_deref() {
            Some(label) if !self.label_fits => {
                crate::ui::edit::wrap_text_line_count(label, self.room)
            }
            _ => 0,
        };
        self.segments.len() + label_rows
    }
}

pub(super) fn labelled_row_layout<'t>(
    cells: TaskRowCells,
    title: &'t str,
    label: Option<&str>,
) -> RowLayout<'t> {
    let room = cells.room;
    let segments = crate::ui::edit::wrap_text_lines(title, room);
    let label = label
        .map(|label| present_line(label, usize::MAX))
        .filter(|label| !label.is_empty());
    let last_w = segments.last().map(|text| display_width(text)).unwrap_or(0);
    let label_fits = label
        .as_deref()
        .is_some_and(|label| display_width(label) + 2 + last_w <= room);
    RowLayout {
        segments,
        label,
        label_fits,
        room,
    }
}

/// The cells before the live line's `└` (`    └─ `): wrapped title lines above a live line
/// carry their `│` gutter right after them.
const LIVE_GUTTER_INDENT: &str = "    ";

/// The dim line under a board row that says in plain words what is going on: who a block or
/// review waits on and for how long, or what an on-deck task still runs after. `None` for a
/// row with nothing to say, and for notices. A block or review peek opens with the same text.
pub fn live_line(task: &Task, tasks: &[Arc<Task>], now: SystemTime) -> Option<String> {
    if task.archived {
        return None;
    }
    status_line(task, tasks, now)
}

/// The dim line a board row paints under itself, only for what is addressed to you: the
/// asker's own words on a block or review on you, `@claude: <message> · 25s`, or a finished or
/// deleted blocker to unblock. A block or review on you with nothing to say paints no line (the
/// NEEDS YOU header says it), and a row waiting elsewhere says so in its label instead. The
/// peek and the task page keep the status words of [`live_line`].
pub fn row_live_line(task: &Task, tasks: &[Arc<Task>], now: SystemTime) -> Option<String> {
    use crate::ui::queue::{block_wait, BlockWait};
    if task.archived || task.status == HumanStatus::Done || task.is_notice() {
        return None;
    }
    match block_wait(task, tasks)? {
        BlockWait::BlockerDone(_) | BlockWait::BlockerGone(_) => status_line(task, tasks, now),
        BlockWait::Elsewhere => None,
        BlockWait::You => {
            let block = open_block(task)?;
            let (message, at) = block_message(block)?;
            let asker = if block.by == crate::domain::OWNER {
                String::new()
            } else {
                format!("@{}: ", block.by)
            };
            Some(format!("{asker}{message} · {}", format_age(now, at)))
        }
    }
}

pub use crate::queue::{assignee_handle, step_progress_label};

/// The row label's lead, in the peek's words: what a block or review waiting elsewhere waits
/// on (`waiting on @pi`, `waiting on T1`, `@pi reviewing`), then `after T202, T205` for an
/// on-deck task with unfinished prerequisites, then `before T3, T4` for the unfinished tasks
/// that run after this one. `None` when there is nothing to say. The peek's footer never
/// carries it: the peek says it in its own lines.
pub fn row_wait_label(task: &Task, tasks: &[Arc<Task>]) -> Option<String> {
    row_wait_label_linked(task, tasks, || before_numbers(task, tasks))
}

/// [`row_wait_label`] with the tasks that run after `task` supplied by the caller.
pub(super) fn row_wait_label_linked(
    task: &Task,
    tasks: &[Arc<Task>],
    before_numbers: impl FnOnce() -> Vec<u64>,
) -> Option<String> {
    use crate::ui::queue::{block_wait, BlockWait};
    if task.archived || task.status == HumanStatus::Done || task.is_notice() {
        return None;
    }
    let elsewhere = (block_wait(task, tasks) == Some(BlockWait::Elsewhere))
        .then(|| open_block(task))
        .flatten()
        .map(|block| {
            let on = crate::ui::terminal_text(&one_line(&block.on.label()));
            if block.is_review() {
                format!("{on} reviewing")
            } else {
                format!("waiting on {on}")
            }
        });
    let waiting = waiting_after(task, tasks);
    let after = (!waiting.is_empty()
        && matches!(task.status, HumanStatus::Ready | HumanStatus::Open))
    .then(|| {
        let names = waiting.iter().map(|prerequisite| prerequisite.name);
        format!("after {}", task_list(names))
    });
    let waiting_before: Vec<u64> = before_numbers()
        .into_iter()
        .filter(|number| {
            live_task(tasks, *number).is_some_and(|other| other.status != HumanStatus::Done)
        })
        .collect();
    let before =
        (!waiting_before.is_empty()).then(|| format!("before {}", task_list(waiting_before)));
    let lead = [elsewhere, after, before]
        .into_iter()
        .flatten()
        .collect::<Vec<_>>()
        .join(" · ");
    (!lead.is_empty()).then_some(lead)
}

/// `◆2`: how many artifacts a board row's task has; `None` without any.
pub fn row_artifact_label(task: &Task) -> Option<String> {
    (!task.artifacts.is_empty()).then(|| format!("◆{}", task.artifacts.len()))
}

/// `due Mar 15` or `overdue Mar 15` (adding the year when it differs from today) for a live
/// board row. Done tasks, archived tasks, notices, and undated tasks paint nothing.
pub fn row_due_label(task: &Task, now: SystemTime) -> Option<String> {
    if task.status == HumanStatus::Done || task.archived || task.is_notice() {
        return None;
    }
    let due = task.due.as_deref()?;
    let (today, secs_to_midnight) = crate::domain::local_day_and_secs_to_midnight(now);
    let label = crate::domain::format_board_due(due, today)?;
    // Wake an idle board at local midnight (capped at 1h to catch DST or timezone shifts) so
    // `due` flips to `overdue` and year suffixes update without input.
    crate::age::note_change_in(std::time::Duration::from_secs(
        secs_to_midnight.clamp(1, 3600),
    ));
    Some(label)
}

/// [`step_progress_label`] for a board row; archived tasks and notices say nothing.
pub fn row_step_label(task: &Task) -> Option<String> {
    if task.archived || task.is_notice() {
        return None;
    }
    let done = task.steps.iter().filter(|step| step.done).count();
    step_progress_label(task.status, done, task.steps.len())
}

/// The task's open block or review record, when it matches the status.
pub(super) fn open_block(task: &Task) -> Option<&crate::domain::Block> {
    let review = task.status == HumanStatus::Review;
    task.block
        .as_ref()
        .filter(|block| block.is_review() == review)
}

/// What a block or review says to the board row, and since when: the asker's newest reply
/// when it came after yours, else the needs (then the why) of a block or the done of a review.
/// A deleted reply never counts, and nobody else's reply hides the asker's.
pub(super) fn block_message(block: &crate::domain::Block) -> Option<(String, SystemTime)> {
    let newest = |by: &str| {
        block
            .replies
            .iter()
            .enumerate()
            .rfind(|(_, reply)| !reply.deleted && reply.by == by)
    };
    let yours = newest(crate::domain::OWNER).map(|(index, _)| index);
    let reply = newest(&block.by)
        .filter(|(index, reply)| !reply.is_owner() && yours.is_none_or(|yours| *index > yours))
        .map(|(_, reply)| (reply.text.as_str(), reply.at));
    let own = if block.is_review() {
        block.done.as_deref()
    } else {
        block.needs.as_deref().or(block.why.as_deref())
    };
    reply
        .or_else(|| own.map(|text| (text, block.at)))
        .map(|(text, at)| (one_line(text).trim().to_string(), at))
        .filter(|(text, _)| !text.is_empty())
}

/// A multi-line field flattened onto one line, as the peek shows it.
pub(super) fn one_line(text: &str) -> String {
    text.replace(['\n', '\r'], " ")
}

/// [`live_line`] whether or not the task is archived: the task page's BLOCKED or REVIEW section
/// leads with it, and an archived task's page still shows its open block.
pub fn status_line(task: &Task, tasks: &[Arc<Task>], now: SystemTime) -> Option<String> {
    use crate::ui::queue::{block_wait, BlockWait};
    if task.status == HumanStatus::Done || task.is_notice() {
        return None;
    }
    let age = |at: Option<SystemTime>| {
        at.map(|at| format!(" · {}", format_age(now, at)))
            .unwrap_or_default()
    };
    let review = task.status == HumanStatus::Review;
    let block = task
        .block
        .as_ref()
        .filter(|block| block.is_review() == review);
    let Some(wait) = block_wait(task, tasks) else {
        let waiting = waiting_after(task, tasks);
        if waiting.is_empty() || !matches!(task.status, HumanStatus::Ready | HumanStatus::Open) {
            return None;
        }
        let list = waiting
            .into_iter()
            .map(|it| format!("{} ({})", it.name, it.word()))
            .collect::<Vec<_>>()
            .join(", ");
        return Some(format!("after {list}"));
    };
    let blocker = |number: u64| {
        tasks
            .iter()
            .find(|other| other.number == Some(number) && !other.is_notice())
    };
    // Who raised the block or review, and since when: kept whoever it waits on.
    let asker = block
        .map(|block| block.by.as_str())
        .filter(|by| *by != crate::domain::OWNER)
        .map(|by| format!("@{by} "))
        .unwrap_or_default();
    let since = block
        .map(|block| block.at)
        .unwrap_or_else(|| task.status_changed_at());
    Some(match wait {
        BlockWait::You => {
            let what = if review {
                "needs your review"
            } else {
                "blocked on you"
            };
            format!("{asker}{what}{}", age(Some(since)))
        }
        BlockWait::BlockerDone(number) => format!(
            "T{number} is done · unblock it{}",
            age(blocker(number).map(|task| task.status_changed_at()))
        ),
        BlockWait::BlockerGone(number) => format!(
            "T{number} was deleted · unblock it{}",
            age(blocker(number).and_then(|task| task.soft_deleted_at()))
        ),
        BlockWait::Elsewhere => {
            let on = block.map(|block| block.on.label()).unwrap_or_default();
            let what = if review {
                format!("needs a review from {on}")
            } else {
                format!("blocked on {on}")
            };
            format!("{asker}{what}{}", age(Some(since)))
        }
    })
}

/// The live task carrying `number`, from the board's task slice.
pub(super) fn live_task(tasks: &[Arc<Task>], number: u64) -> Option<&Task> {
    tasks
        .iter()
        .map(Arc::as_ref)
        .find(|task| task.number == Some(number) && !task.soft_deleted && !task.is_notice())
}

/// A task that another runs after, for people.
pub struct Prerequisite {
    pub name: TaskName,
    /// `None` for one that is not here.
    status: Option<HumanStatus>,
}

impl Prerequisite {
    fn is_done(&self) -> bool {
        self.status == Some(HumanStatus::Done)
    }

    /// `started`, or `pending` for one that Home has not numbered yet.
    fn word(&self) -> &'static str {
        match self.status {
            Some(status) if self.name.number().is_some() || self.is_done() => {
                crate::domain::status_word(status)
            }
            _ => "pending",
        }
    }
}

/// The tasks named by `after` and `after_ids`. A deleted one is no prerequisite any more.
pub fn prerequisites(after: &[u64], after_ids: &[Uuid], tasks: &[Arc<Task>]) -> Vec<Prerequisite> {
    let numbered = after.iter().filter_map(|number| {
        Some(Prerequisite {
            name: TaskName::Number(*number),
            status: Some(live_task(tasks, *number)?.status),
        })
    });
    let named = after_ids.iter().filter_map(|id| {
        let known = tasks.iter().find(|other| other.id == *id);
        if known.is_some_and(|known| known.soft_deleted) {
            return None;
        }
        let name = known.and_then(|known| known.name());
        let name = name.unwrap_or_else(|| {
            let here = tasks.iter().map(|task| task.id);
            let beside = here.chain(after_ids.iter().copied());
            TaskName::Local(crate::domain::local_handle(*id, beside))
        });
        let status = known.map(|known| known.status);
        Some(Prerequisite { name, status })
    });
    numbered.chain(named).collect()
}

/// The [`prerequisites`] that `task` still waits on.
fn waiting_after(task: &Task, tasks: &[Arc<Task>]) -> Vec<Prerequisite> {
    let mut waiting = prerequisites(&task.after, &task.after_ids, tasks);
    waiting.retain(|prerequisite| !prerequisite.is_done());
    waiting
}

/// `T202, L-a3f2`.
pub(super) fn task_list(names: impl IntoIterator<Item = impl Into<TaskName>>) -> String {
    names
        .into_iter()
        .map(|name| name.into().to_string())
        .collect::<Vec<_>>()
        .join(", ")
}

/// The peek's links: `after T202 · started, L-a3f2 · pending` and the read-only `before T203`.
pub fn after_peek_lines(task: &Task, tasks: &[Arc<Task>]) -> Vec<String> {
    let mut lines = Vec::new();
    let after = prerequisites(&task.after, &task.after_ids, tasks);
    let after = after
        .into_iter()
        .map(|it| format!("{} · {}", it.name, it.word()))
        .collect::<Vec<_>>();
    if !after.is_empty() {
        lines.push(format!("after {}", after.join(", ")));
    }
    let before = before_numbers(task, tasks);
    if !before.is_empty() {
        lines.push(format!("before {}", task_list(before)));
    }
    lines
}

/// One frame's lookups over its task list: where each task sits, and which tasks run after
/// each number. Built once per frame so a row costs a lookup, not a scan of every task.
pub(crate) struct FrameLinks {
    by_id: std::collections::HashMap<Uuid, usize>,
    /// For each number, the live, unarchived tasks listing it in `after`, sorted.
    before: std::collections::HashMap<u64, Vec<u64>>,
}

impl FrameLinks {
    pub(crate) fn build(tasks: &[Arc<Task>]) -> Self {
        let mut by_id = std::collections::HashMap::with_capacity(tasks.len());
        let mut before: std::collections::HashMap<u64, Vec<u64>> = std::collections::HashMap::new();
        for (index, task) in tasks.iter().enumerate() {
            // The first task with an id wins, as a scan from the front finds it.
            by_id.entry(task.id).or_insert(index);
            if task.after.is_empty() || task.soft_deleted || task.is_notice() || task.archived {
                continue;
            }
            let Some(number) = task.number else {
                continue;
            };
            for prerequisite in &task.after {
                before.entry(*prerequisite).or_default().push(number);
            }
        }
        for numbers in before.values_mut() {
            numbers.sort_unstable();
        }
        Self { by_id, before }
    }

    pub(crate) fn task<'t>(&self, tasks: &'t [Arc<Task>], id: Uuid) -> Option<&'t Task> {
        self.by_id
            .get(&id)
            .and_then(|index| tasks.get(*index))
            .map(Arc::as_ref)
    }

    /// [`before_numbers`] from the index.
    pub(crate) fn before(&self, task: &Task) -> Vec<u64> {
        task.number
            .and_then(|number| self.before.get(&number))
            .cloned()
            .unwrap_or_default()
    }
}

/// The live, unarchived tasks that run after `task`, by number.
pub fn before_numbers(task: &Task, tasks: &[Arc<Task>]) -> Vec<u64> {
    let Some(number) = task.number else {
        return Vec::new();
    };
    let mut before: Vec<u64> = tasks
        .iter()
        .filter(|other| {
            !other.soft_deleted
                && !other.is_notice()
                && !other.archived
                && other.after.contains(&number)
        })
        .filter_map(|other| other.number)
        .collect();
    before.sort_unstable();
    before
}

// Unit-test adapter: inspect the same first wrapped line the board paints.
#[cfg(test)]
pub(super) fn paint_task_row(row: &TaskRowPaint<'_>, geo: &TierGeometry) -> Line<'static> {
    paint_task_row_lines(row, geo, 0, false).remove(0).line
}

/// Paint a task row with extra leading cells reserved for a containing visual group.
fn paint_task_row_with_indent(
    row: &TaskRowPaint<'_>,
    geo: &TierGeometry,
    leading_indent: usize,
    label: Option<&str>,
) -> Line<'static> {
    let row_w = geo.row_width as usize;
    let title_budget = row_w;

    let glyph = crate::ui::terminal_text(row.glyph);
    let marker = match (row.selected, row.marked) {
        (true, true) => "▸▪",
        (true, false) => "▸ ",
        (false, true) => "▪ ",
        (false, false) => "  ",
    };
    let prefix = format!("{}{marker}{glyph} ", " ".repeat(leading_indent));
    let identifier = row.identifier.unwrap_or_default();
    let identifier_gap = if identifier.is_empty() { "" } else { " " };
    let title_room = title_budget
        .saturating_sub(display_width(&prefix))
        .saturating_sub(display_width(identifier))
        .saturating_sub(display_width(identifier_gap));
    let title = present_line(row.title, title_room);
    let left_w = display_width(&prefix)
        .saturating_add(display_width(identifier))
        .saturating_add(display_width(identifier_gap))
        .saturating_add(display_width(&title));

    let label = label
        .map(|label| present_line(label, row_w))
        .filter(|label| !label.is_empty() && left_w + 2 + display_width(label) <= row_w);
    let label_w = label.as_deref().map(display_width).unwrap_or(0);
    let leader = " ".repeat(row_w.saturating_sub(left_w).saturating_sub(label_w));

    let (title_style, identifier_style, leader_style) = if row.dim {
        (style_dim(), style_dim(), style_dim())
    } else {
        (
            if row.title_bold {
                style_bold()
            } else {
                style_plain()
            },
            style_dim(),
            style_dim(),
        )
    };

    let mut spans: Vec<Span<'static>> = Vec::with_capacity(5);
    spans.push(Span::styled(prefix, title_style));
    if !identifier.is_empty() {
        spans.push(Span::styled(identifier.to_string(), identifier_style));
        spans.push(Span::styled(identifier_gap.to_string(), title_style));
    }
    spans.push(Span::styled(title, title_style));
    if !leader.is_empty() {
        spans.push(Span::styled(leader, leader_style));
    }
    if let Some(label) = label {
        spans.push(Span::styled(label, style_dim()));
    }
    bound_line(Line::from(spans), row_w)
}
