//! Queue Board Renderer: mono painters and full-frame queue chrome.
//!
//! Pure helpers that take geometry + row content → ratatui `Line`/`Span` using only
//! `Modifier::{BOLD, DIM, UNDERLINED, REVERSED}`, plus [`draw_queue_frame`] for the
//! the deck-only board skeleton.

use std::collections::{BTreeMap, BTreeSet};
use std::path::Path;
use std::sync::Arc;
use std::time::{Duration, SystemTime};

use ratatui_core::buffer::Buffer;
use ratatui_core::layout::{Alignment, Rect};
use ratatui_core::style::{Color, Modifier, Style};
use ratatui_core::terminal::Frame;
use ratatui_core::text::{Line, Span, Text};
use uuid::Uuid;

use super::capture::CaptureField;
use super::edit::{escaped_line_window, place_edit_cursor, place_edit_cursor_at, EditBuffer};
use super::present_line;
use super::queue::{GroupBy, NavTab, ProjectRow, QueueSection, QueueView, SectionKind};
use super::scrollbar;
use super::tier::{Tier, TierGeometry};
use crate::domain::{HumanStatus, Task, TaskScope};

/// Cells reserved by every field label (`" title "`, `" notes "`, `" scope "`): all
/// three are built to the same width so the field column lines up across rows.
pub(crate) const EDIT_FIELD_LABEL_WIDTH: u16 = 9;

/// Cells left for a field's text after its label, at the frame's actual paint width.
///
/// This is the width the board must window the draft to *before* handing it to the
/// overlay: painting re-truncates from the head with `present_line`, which has no cursor
/// context, so a window computed against any other width detaches the cursor from what is
/// actually on screen.
pub(crate) fn editor_field_width(geo: &TierGeometry) -> usize {
    (geo.row_width as usize).saturating_sub(EDIT_FIELD_LABEL_WIDTH as usize)
}

/// Rows an open title/notes/capture editor may paint from `viewport_top` without writing
/// into the rule, status, or verb chrome below it.
pub(crate) fn editor_row_budget(geo: &TierGeometry) -> u16 {
    let top = geo.viewport_top;
    let mut limit = geo.height;
    for row in [geo.rule_row, geo.status_row, geo.verb_row]
        .into_iter()
        .flatten()
    {
        limit = limit.min(row);
    }
    limit.saturating_sub(top).max(1)
}

/// Modifiers allowed on the queue surfaces.
pub const MONO_MODIFIERS: Modifier = Modifier::BOLD
    .union(Modifier::DIM)
    .union(Modifier::UNDERLINED)
    .union(Modifier::REVERSED);

/// Style with only the allowed mono modifiers; never sets fg/bg.
pub fn mono_style(modifier: Modifier) -> Style {
    Style::default().add_modifier(modifier.intersection(MONO_MODIFIERS))
}

pub fn style_plain() -> Style {
    Style::default()
}

pub fn style_bold() -> Style {
    mono_style(Modifier::BOLD)
}

/// Heading body: bold and underlined, so it does not collapse into `**strong**`.
pub fn style_heading() -> Style {
    mono_style(Modifier::BOLD.union(Modifier::UNDERLINED))
}

pub fn style_dim() -> Style {
    mono_style(Modifier::DIM)
}

pub fn style_underline() -> Style {
    mono_style(Modifier::UNDERLINED)
}

pub fn style_reverse() -> Style {
    mono_style(Modifier::REVERSED)
}

pub fn style_reverse_dim() -> Style {
    mono_style(Modifier::REVERSED.union(Modifier::DIM))
}

pub fn style_reverse_bold() -> Style {
    mono_style(Modifier::REVERSED.union(Modifier::BOLD))
}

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
struct TaskRowCells {
    row_w: usize,
    prefix_cells: usize,
    identifier_width: usize,
    identifier_gap: usize,
    title_x: usize,
    room: usize,
}

fn task_row_cells(
    glyph: &str,
    identifier: Option<&str>,
    geo: &TierGeometry,
    leading_indent: usize,
) -> TaskRowCells {
    let row_w = geo.row_width.saturating_sub(2) as usize;
    let glyph_cells = display_width(&super::terminal_text(glyph));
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
struct RowLayout<'t> {
    segments: Vec<std::borrow::Cow<'t, str>>,
    label: Option<String>,
    label_fits: bool,
    room: usize,
}

impl RowLayout<'_> {
    fn row_count(&self) -> usize {
        let label_rows = match self.label.as_deref() {
            Some(label) if !self.label_fits => {
                crate::ui::edit::wrap_text_line_count(label, self.room)
            }
            _ => 0,
        };
        self.segments.len() + label_rows
    }
}

fn labelled_row_layout<'t>(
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

/// An assignee as its handle: `@claude`, `@dana`, or `@you` (your configured name).
pub fn assignee_handle(name: &str) -> String {
    format!(
        "@{}",
        super::terminal_text(&crate::domain::display_name(name))
    )
}

/// The row label's lead, in the peek's words: what a block or review waiting elsewhere waits
/// on (`waiting on @pi`, `waiting on T1`, `@pi reviewing`), then `after T202, T205` for an
/// on-deck task with unfinished prerequisites, then `before T3, T4` for the unfinished tasks
/// that run after this one. `None` when there is nothing to say. The peek's footer never
/// carries it: the peek says it in its own lines.
pub fn row_wait_label(task: &Task, tasks: &[Arc<Task>]) -> Option<String> {
    row_wait_label_linked(task, tasks, || before_numbers(task, tasks))
}

/// [`row_wait_label`] with the tasks that run after `task` supplied by the caller.
fn row_wait_label_linked(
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
            let on = super::terminal_text(&one_line(&block.on.label()));
            if block.is_review() {
                format!("{on} reviewing")
            } else {
                format!("waiting on {on}")
            }
        });
    let waiting = waiting_after(task, tasks);
    let after = (!waiting.is_empty()
        && matches!(task.status, HumanStatus::Ready | HumanStatus::Open))
    .then(|| format!("after {}", task_list(waiting)));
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

/// How far a live task's steps have come, `steps 3/5`, for its row label and its `tsk list`
/// row. Only started, blocked and review tasks with at least one step say it: a count on a
/// task nobody is working on reads as noise.
pub fn step_progress_label(status: HumanStatus, done: usize, total: usize) -> Option<String> {
    let live = matches!(
        status,
        HumanStatus::Started | HumanStatus::Blocked | HumanStatus::Review
    );
    (live && total > 0).then(|| format!("steps {done}/{total}"))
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
fn open_block(task: &Task) -> Option<&crate::domain::Block> {
    let review = task.status == HumanStatus::Review;
    task.block
        .as_ref()
        .filter(|block| block.is_review() == review)
}

/// What a block or review says to the board row, and since when: the asker's newest reply
/// when it came after yours, else the needs (then the why) of a block or the done of a review.
/// A deleted reply never counts, and nobody else's reply hides the asker's.
fn block_message(block: &crate::domain::Block) -> Option<(String, SystemTime)> {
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
fn one_line(text: &str) -> String {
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
            .map(|number| {
                let status = live_task(tasks, number)
                    .map_or(HumanStatus::Open, |prerequisite| prerequisite.status);
                format!("T{number} ({})", crate::domain::status_word(status))
            })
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
fn live_task(tasks: &[Arc<Task>], number: u64) -> Option<&Task> {
    tasks
        .iter()
        .map(Arc::as_ref)
        .find(|task| task.number == Some(number) && !task.soft_deleted && !task.is_notice())
}

/// The prerequisites `task` still waits on: live tasks not yet done.
pub fn waiting_after(task: &Task, tasks: &[Arc<Task>]) -> Vec<u64> {
    task.after
        .iter()
        .copied()
        .filter(|number| {
            live_task(tasks, *number).is_some_and(|task| task.status != HumanStatus::Done)
        })
        .collect()
}

/// `T202, T205`.
fn task_list(numbers: impl IntoIterator<Item = u64>) -> String {
    numbers
        .into_iter()
        .map(|number| format!("T{number}"))
        .collect::<Vec<_>>()
        .join(", ")
}

/// The peek's links: `after T202 · started, T205 · done` and the read-only `before T203`.
pub fn after_peek_lines(task: &Task, tasks: &[Arc<Task>]) -> Vec<String> {
    let mut lines = Vec::new();
    let after = task
        .after
        .iter()
        .filter_map(|number| {
            live_task(tasks, *number).map(|prerequisite| {
                format!(
                    "T{number} · {}",
                    crate::domain::status_word(prerequisite.status)
                )
            })
        })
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
fn paint_task_row(row: &TaskRowPaint<'_>, geo: &TierGeometry) -> Line<'static> {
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

    let glyph = super::terminal_text(row.glyph);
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

/// Present untrusted text into a single mono-styled line bounded to `width` cells.
pub fn paint_bounded_line(text: &str, width: u16, style: Style) -> Line<'static> {
    let shown = present_line(text, width as usize);
    let style = strip_color(style);
    bound_line(Line::from(Span::styled(shown, style)), width as usize)
}

/// Drop any color from a style and keep only mono modifiers.
pub fn strip_color(style: Style) -> Style {
    let mut cleaned =
        Style::default().add_modifier(style.add_modifier.intersection(MONO_MODIFIERS));
    if !style.sub_modifier.is_empty() {
        cleaned = cleaned.remove_modifier(style.sub_modifier.intersection(MONO_MODIFIERS));
    }
    cleaned
}

/// Panic if `text` contains ANSI SGR foreground/background/palette color codes.
///
/// Bold (1), dim (2), underline (4), reverse (7), reset (0), and their off codes
/// are allowed. Intended for golden-frame scans.
pub fn assert_no_color_sgr(text: &str) {
    if let Some(hit) = find_color_sgr(text) {
        panic!("AC-13: forbidden SGR color sequence in frame: {hit:?}");
    }
}

/// Panic if any cell carries a non-reset color or a modifier outside the mono set.
pub fn assert_buffer_mono(buffer: &Buffer) {
    let area = buffer.area;
    for y in area.top()..area.bottom() {
        for x in area.left()..area.right() {
            let cell = &buffer[(x, y)];
            assert!(
                cell.fg == Color::Reset,
                "AC-13: cell ({x},{y}) has fg color {:?}",
                cell.fg
            );
            assert!(
                cell.bg == Color::Reset,
                "AC-13: cell ({x},{y}) has bg color {:?}",
                cell.bg
            );
            let extra = cell.modifier.difference(MONO_MODIFIERS);
            assert!(
                extra.is_empty(),
                "AC-13: cell ({x},{y}) has non-mono modifiers {extra:?}"
            );
        }
    }
}

// ---------------------------------------------------------------------------
// Full-frame queue board
// ---------------------------------------------------------------------------

/// One verb-bar entry (key chord + short label).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct VerbEntry<'a> {
    pub key: &'a str,
    pub label: &'a str,
    /// How readily the entry leaves a footer too narrow for it ([`fit_verbs`]). `0` is
    /// essential (the primary action, save, the way out, `? help`) and stays (all but
    /// [`COMMANDS_VERB`], which goes when the essentials overflow); otherwise the
    /// highest number goes first, the rightmost among equals.
    pub shed: u8,
}

/// `: commands`, the palette's footer seat beside `? help`. It is essential like `? help`, but a
/// footer too narrow for its essentials drops it first ([`fit_verbs`]).
pub const COMMANDS_VERB: VerbEntry<'static> = VerbEntry {
    key: ":",
    label: "commands",
    shed: 0,
};

/// One palette command row for overlay paint.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PaletteCommandRow {
    pub label: String,
    pub selected: bool,
}

/// One steps step as the task page paints it: done flag + text, already extracted
/// from storage by the view model. The page payload consumes these views and never the
/// raw `Task.steps`, so later surfaces swap consumers without touching storage.
#[derive(Debug, Clone)]
pub struct StepView {
    pub done: bool,
    /// Word-boundary wrapped text rows. The first carries the step glyph, later rows align
    /// under its text so step content never truncates at the page edge.
    pub rows: Vec<String>,
    /// A positioned add draft painted between stored steps (`ctrl+a` below a selected
    /// step). It is not a stored step: cursor, mark, count, and hit indices skip it.
    pub inserted: bool,
}

/// One painted row of a task-page section (BLOCKED, REVIEW, PAPER TRAIL), and what a click on
/// it does. Rows come pre-wrapped.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct BlockPageRow {
    pub text: String,
    pub kind: BlockRowKind,
    /// The first row of the selected ring stop carries the `▸` gutter.
    pub selected: bool,
    pub target: Option<QueueHitTarget>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum BlockRowKind {
    Plain,
    Dim,
    Bold,
    /// The full-width rule closing the section above the notes.
    Rule,
}

/// The task page's in-place step editor. Its rows replace the selected stored step's text, or
/// follow the stored rows while an add is pending, so the editor never takes over the footer.
#[derive(Debug, Clone)]
pub struct InlineStepEditor<'a> {
    pub index: usize,
    pub cursor_row: u16,
    pub cursor_col: u16,
    pub refusal: Option<&'a str>,
}

/// A focused one-line input in the board's shared bottom slot. The slot reserves
/// breathing rows around the status-row input, places the cursor after the two-cell
/// prompt, and keeps any refusal on the line itself. New one-line capture surfaces
/// supply their text, placeholder, and optional message rather than creating their
/// own footer geometry.
#[derive(Debug, Clone)]
pub struct BottomInputSlot<'a> {
    pub text: String,
    pub cursor_col: u16,
    pub placeholder: &'static str,
    pub refusal: Option<&'a str>,
    /// A contextual refusal that needs its own row above the input. Empty-text
    /// refusals belong in `refusal` so they never cover the cursor.
    pub message: Option<&'a str>,
    /// Wrapped continuation rows painting ABOVE the input line, top row first.
    /// Empty for single-line drafts; a multiline draft also suppresses `message`,
    /// which shares those rows.
    pub above_rows: Vec<String>,
    /// Vertical offset of the terminal caret above the input line (0 = on it).
    pub cursor_row_offset: u16,
}

impl<'a> BottomInputSlot<'a> {
    /// The single-line shape every existing editor paints.
    pub fn single_line(text: String, cursor_col: u16, placeholder: &'static str) -> Self {
        Self {
            text,
            cursor_col,
            placeholder,
            refusal: None,
            message: None,
            above_rows: Vec::new(),
            cursor_row_offset: 0,
        }
    }
}

/// Transient overlay painted above the queue frame (palette, help, scope dropdown).
/// Variant payloads live one per frame and rebuild each paint, so the size
/// difference between them is not worth boxing.
#[allow(clippy::large_enum_variant)]
#[derive(Debug, Clone, Default)]
pub enum QueueOverlay<'a> {
    #[default]
    None,
    /// Searchable command palette (`:`).
    Palette {
        query: &'a str,
        commands: &'a [PaletteCommandRow],
    },
    /// Help card (`?`).
    Help {
        query: &'a str,
        lines: &'a [String],
        /// First list row in view; the painter clamps it to the rows that fit.
        scroll: usize,
    },
    /// Launch card: the two-choice archived-project modal.
    /// The block card: why, on and needs for the cursor task or a marked set.
    BlockCard(BlockCardPaint),
    /// A decision card: dispatched worktree cleanup (the cursor task or a marked set), and the
    /// relaunch, start-anyway and bulk start cards, which share its layout and option selector.
    CleanupConfirm {
        title: CleanupTitle,
        lines: Vec<CleanupCardLine>,
        /// First visible body row; clamped to what fits.
        scroll: usize,
        /// Scroll the `▸` option into view over `scroll`.
        follow: bool,
    },
    /// Project-scope dropdown from the selector chip.
    ScopeDropdown {
        options: &'a [String],
        selected: usize,
        /// Picker tabs (main/archived). None for non-picker uses.
        tabs: Option<PickerTabsPaint>,
        /// Card title override (the searchable list pickers name themselves).
        title: Option<&'a str>,
        /// Search query echoed in the card title (searchable list pickers).
        query: Option<&'a str>,
        /// The assignee picker's cursor is on a person: the legend offers `ctrl+x remove`.
        removable: bool,
        /// The project title editor on the highlighted row: its draft and cursor (characters).
        editing: Option<(&'a str, usize)>,
    },
    /// The task picker: a search box with the chosen tasks pinned above the matches.
    AfterPicker(AfterPickerPaint<'a>),
    /// Inline title edit surface (accordion row on standard; full takeover on compact).
    EditTitle { draft: String, cursor_col: u16 },
    /// Full-width notes editor (standard or compact takeover).
    EditNotes {
        /// Pre-wrapped lines for the draft (label already accounted by caller).
        rows: Vec<String>,
        cursor_row: u16,
        cursor_col: u16,
    },
    /// Single-line capture painted into the two bottom chrome rows, never covering the queue.
    QuickAdd {
        input: BottomInputSlot<'a>,
        /// Where Enter saves this draft, named for the user (`desk` / project name).
        destination: String,
        recovery: bool,
    },
    /// Active-lens search, painted in the same shared footer slot as quick-add.
    Search { input: BottomInputSlot<'a> },
    /// The task page: a full-height, view-first takeover for one bound task. `focus` is
    /// `None` in view mode; field edits focus the same drafts the board form carries.
    TaskPage {
        /// The title's wrapped rows. Row 0 carries the status glyph; later rows are
        /// bare segments the painter indents under it. View mode wraps the stored
        /// title; edit mode wraps the draft.
        header_rows: Vec<String>,
        /// Dim leading identifier on a persisted task page in view mode only.
        header_identifier: Option<String>,
        /// Task the header identifier refers to, kept separate from paint text for hit testing.
        header_identifier_task: Option<Uuid>,
        /// Terminal cursor (row, col) inside `header_rows` while the title is edited.
        title_cursor: Option<(u16, u16)>,
        /// The task's status word, dim and right-aligned on the header row.
        status_word: &'static str,
        /// View mode: the wrapped notes windowed by the page scroll. Edit mode: the
        /// cursor-windowed draft rows.
        notes_rows: Vec<String>,
        /// Notes cursor (row, col) while the notes are being edited.
        notes_cursor: Option<(u16, u16)>,
        /// Wrapped note rows hidden below the window, named by the divider's tail.
        more_lines: usize,
        /// The extracted steps step views, in storage order. An inline add contributes a
        /// final transient view, while `stored_step_count` stays tied to persisted steps.
        step_views: Vec<StepView>,
        /// Persisted step count, excluding an inline unsaved add draft.
        stored_step_count: usize,
        /// Absolute index of the step cursor's row, when active. The painter turns it
        /// into the row's `▸` gutter marker.
        step_cursor: Option<usize>,
        /// Whether the trailing `+ step` control owns selection.
        step_add_selected: bool,
        /// First step index the section's window shows (the cursor's scroll window).
        step_scroll: usize,
        /// Absolute index of the step the delete verb visibly marked, when armed.
        step_marked: Option<usize>,
        /// The page's in-place add/rename step draft, if one is active.
        inline_step_editor: Option<InlineStepEditor<'a>>,
        /// The BLOCKED section ahead of the notes, its rule last. Empty unless blocked.
        block_rows: Vec<BlockPageRow>,
        /// Reply box caret: (block row, column) while the reply box is open.
        block_cursor: Option<(usize, u16)>,
        /// The PAPER TRAIL section after the steps. Empty outside view mode.
        trail_rows: Vec<BlockPageRow>,
        /// The thread field still uses the shared bottom input slot.
        bottom_input: Option<BottomInputSlot<'a>>,
        /// Footer: assignee · base · thread · scope.
        meta: String,
        /// Display offset of the assignee inside `meta`.
        meta_assignee_x: Option<u16>,
        /// Display width of the assignee inside `meta`.
        meta_assignee_width: u16,
        /// Display offset and width of the dispatch base inside `meta`.
        meta_base_x: Option<u16>,
        meta_base_width: u16,
        /// Display offset of the scope inside `meta`. The number is chrome, not a scope hit.
        meta_scope_x: u16,
        /// Display width of scope inside `meta`, carried separately so mouse geometry never
        /// parses user-controlled project names from rendered text.
        meta_scope_width: u16,
        /// Display width of the rendered Thread segment, including its separator.
        thread_slot_width: Option<u16>,
        /// Which field owns the cursor, if any (view mode: none).
        focus: Option<CaptureField>,
        scope_dropdown: Option<FormDropdown<'a>>,
    },
}

/// Paint input for the block or review card. Field text arrives raw; the painter wraps it.
#[derive(Debug, Clone)]
pub struct BlockCardPaint {
    pub title: String,
    /// The review card: done, check, next and on instead of why, on and needs.
    pub review: bool,
    pub why: String,
    pub needs: String,
    pub done: String,
    /// One check per line.
    pub checks: String,
    pub next: String,
    /// `you`, `task`, `agent` or `other`.
    pub on_kind: &'static str,
    /// The typed task number, agent or text, for `task`, `agent` and `other`.
    pub on_text: String,
    /// Focused field and its caret, counted in characters: 0 why, 1 on, 2 needs on a block
    /// card; 0 done, 1 check, 2 next, 3 on on a review card.
    pub focus: usize,
    pub cursor: usize,
    pub refusal: Option<String>,
    /// Editing an open block: Enter saves rather than blocks.
    pub edit: bool,
}

/// Footer chooser state embedded in its parent form overlay.
#[derive(Debug, Clone, Copy)]
pub struct FormDropdown<'a> {
    pub options: &'a [String],
    pub selected: usize,
    pub field: CaptureField,
    pub anchor_x: u16,
}

/// The reply box open inline under a blocked or review board row: two labelled context lines
/// (why and needs, or done and next), then the draft, then any refusal. Text arrives raw; the
/// painter wraps it.
#[derive(Debug, Clone, Copy)]
pub struct RowReplyPaint<'a> {
    pub task: Uuid,
    pub context: [Option<(&'static str, &'a str)>; 2],
    /// The empty draft's hint: `reply…`, or `feedback to @claude…`.
    pub placeholder: &'a str,
    pub(crate) draft: &'a crate::ui::edit::EditBuffer,
    /// The draft's wrap width, recorded for vertical caret movement.
    pub width: &'a std::cell::Cell<usize>,
    pub refusal: Option<&'a str>,
    /// Place the terminal cursor in the draft (the box owns input).
    pub caret: bool,
}

/// Pure paint input for one queue frame. No app-loop state machines.
#[derive(Debug, Clone)]
pub struct QueueFrameModel<'a> {
    /// Task snapshot (lookups by id; soft-deleted rows are already absent from `view`).
    pub tasks: &'a [Arc<Task>],
    /// Titled projects, stored path to title: a titled project paints its title.
    pub project_titles: &'a BTreeMap<String, String>,
    /// The project title editor on the Projects view's cursor row: its draft and cursor.
    pub project_title_edit: Option<(&'a str, usize)>,
    /// The full path of the project a title editor (row or picker) renames: the idle status
    /// row names it while the editor is open.
    pub title_edit_path: Option<&'a str>,
    /// Precomputed sections + status-line counts.
    pub view: &'a QueueView,
    /// Selected task id, if any.
    pub selection_id: Option<Uuid>,
    /// Session-only bulk selection, independent from the cursor.
    pub marked_ids: BTreeSet<Uuid>,
    /// Persistent navigation paint: the three tabs, slot 2's label, and the
    /// destination's right-side control (thread filter / View selector).
    pub nav: NavPaint,
    /// Which board surface the list paints (section titles and row attribution).
    pub surface: BoardSurface,
    /// Paint `#thread` in row labels (the surface, filter, or grouping does not already say it).
    pub thread_labels: bool,
    /// Paint the project in row labels (the surface, filter, or grouping does not already say it).
    pub show_project_meta: bool,
    /// Name the assignee on the peek's closing line (the filter or `@name` View does not
    /// already say it). Grouping by assignee drops it per section.
    pub assignee_labels: bool,
    /// `z`: rows paint without their `└─` message lines; a row that had one ends its label
    /// with [`HIDDEN_MESSAGE_MARKER`] instead.
    pub messages_hidden: bool,
    /// The projects index rows (Projects surface, Overview view). When `projects_index`
    /// is set the list paints these instead of task sections.
    pub projects: &'a [ProjectRow],
    pub projects_index: bool,
    /// The index row the cursor rests on.
    pub projects_cursor: usize,
    /// The active lens's search query used by the shared footer input and empty state.
    pub search_query: &'a str,
    /// Whether the query is pinned while normal board keys own input.
    pub search_pinned: bool,
    /// Context summary painted above a filtered or cross-project task list.
    pub summary: Option<String>,
    /// Current board lens painted on the idle status row (for example `desk` or
    /// `tsk · #release`). The projects index keeps its selected path instead.
    pub context: String,
    /// Whether `context` is a release-update notice rather than a board lens.
    pub has_update_notice: bool,
    /// The other idle context a status message swaps with `context` (the update notice
    /// or the lens context). The footer reserves the taller of the two, so a message never
    /// resizes the list.
    pub reserve_context: Option<String>,
    /// Optional status-line notice; replaces the default counts when set.
    pub status_message: Option<&'a str>,
    /// Column offset of the delete-notice `ctrl+u undo` control inside `status_message`, when
    /// the notice's own composition put one there: the caller
    /// computes this from the same composition that built `status_message` (see
    /// `board.rs`'s `notice_framed`), so the hit region is never re-derived by searching
    /// `status_message` itself, which is partly user text (the deleted task's title).
    pub status_undo_offset: Option<usize>,
    /// Display width of the exact Undo control named by `status_undo_offset`.
    pub status_undo_width: Option<usize>,
    /// Verb-bar entries (trimmed to the geometry budget at paint time).
    pub verb_items: &'a [VerbEntry<'a>],
    /// Clock for age labels (tests inject a fixed instant).
    pub now: SystemTime,
    /// Optional transient overlay (palette / help / scope dropdown).
    pub overlay: QueueOverlay<'a>,
    /// Session-only read-detail accordion/takeover target (Enter), independent of `overlay`.
    /// Standard: expands inline under the selected row. Compact: full-viewport takeover.
    /// Only painted while `overlay` is `QueueOverlay::None`.
    pub detail_open: Option<Uuid>,
    /// The reply box open under a blocked row (`r`), woven in like the peek.
    pub row_reply: Option<RowReplyPaint<'a>>,
    /// List viewport offset. Scrollbar and the last paint persist this; row click leaves it.
    pub list_scroll: usize,
    /// Nudge `list_scroll` so the selection (or its peek) stays on screen.
    pub follow_list: bool,
    /// The archived group starts collapsed (session-only).
    pub archived_collapsed: bool,
    /// The archived header row holds the selection.
    pub archived_header_selected: bool,
    /// The inbox group starts expanded (session-only).
    pub inbox_collapsed: bool,
    /// The inbox header row holds the selection.
    pub inbox_header_selected: bool,
    /// Every task row paints dim: the read-only archived focus (AC-41).
    pub rows_dim: bool,
    /// Sub-header ids of folded groups (session-only).
    pub folded_groups: BTreeSet<Uuid>,
}

/// Persistent navigation row paint: three fixed tabs plus the destination control.
#[derive(Debug, Clone)]
pub struct NavPaint {
    /// Which tab is active (reverse-bold).
    pub active: NavTab,
    /// Slot 2's label: the selected project's name, `name · archived` in read-only
    /// focus, or the empty-slot affordance `select project`.
    pub slot2_label: String,
    /// Whether slot 2 currently carries a project (its click opens the picker then).
    pub slot2_project: bool,
    /// Right-side control of the active destination.
    pub chip: Option<NavChipPaint>,
    /// The group and sort controls, beside the chip. The projects index sorts its projects
    /// and has no group control.
    pub layout: Option<LayoutPaint>,
}

/// The current group and sort words the header's layout controls paint.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct LayoutPaint {
    /// `None` on the projects index, which has no group control.
    pub group: Option<&'static str>,
    pub sort: &'static str,
    /// The sort a fresh board (or the projects index) starts on.
    pub default_sort: &'static str,
}

impl LayoutPaint {
    /// Ungrouped: a fresh board's grouping.
    pub fn group_is_default(&self) -> bool {
        self.group.is_none_or(|group| group == "none")
    }

    /// A fresh board's sort.
    pub fn sort_is_default(&self) -> bool {
        self.sort == self.default_sort
    }
}

/// The right-side destination control: the project board's thread filter, or the
/// projects index's View selector.
#[derive(Debug, Clone)]
pub struct NavChipPaint {
    pub label: String,
    pub kind: NavChipKind,
    /// An idle control (the unfiltered desk's `all ▾`): dropped rather than given its own
    /// row when the header's controls do not fit beside the tabs.
    pub optional: bool,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum NavChipKind {
    ThreadFilter,
    ProjectsView,
}

/// Which board surface owns the list (drives section titles and row meta).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum BoardSurface {
    Desk,
    Project,
    Projects,
    ThreadView,
}

/// A picker's tab row.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PickerTabsPaint {
    /// The project picker: which list is active and how many entries the archived one
    /// carries.
    Project {
        archived_active: bool,
        archived_count: usize,
        /// The project order's name, painted in the footer as `s sort: name A–Z`.
        sort: &'static str,
    },
    /// A two-tab list picker: `threads` first, then `second` (the project Filter / View
    /// picker's `@assignees`).
    Filter {
        second: crate::ui::board::FilterTab,
        second_active: bool,
    },
    /// The desk filter's three tabs, `threads · projects · @assignees`.
    DeskFilter { active: crate::ui::board::FilterTab },
}

/// Logical control under a painted rectangle (rebuilt every frame).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum QueueHitTarget {
    /// One painted persistent navigation tab.
    NavTab(NavTab),
    /// The active destination's right-side control (thread filter / View selector).
    NavChip,
    /// The visible board search field.
    Search,
    /// One painted row of the projects index, indexed into `QueueView::projects`.
    ProjectRow(usize),
    /// The quick-add input row. Clicking it keeps the already-focused line focused.
    QuickAddInput,
    Task(Uuid),
    /// Dim presentation-only identifier on a persisted task.
    TaskNumber(Uuid),
    Verb(usize),
    /// The DONE section header (painted only while the drawer is open): toggles it shut,
    /// the mouse path onto the same [`BoardIntent::ToggleDoneDrawer`] `z` dispatches
    ///. There is no click to *open* the drawer: closed, it paints no header
    /// row at all, so the palette's "done drawer" command and `z` stay the only routes in.
    ///
    /// [`BoardIntent::ToggleDoneDrawer`]: crate::ui::input::BoardIntent::ToggleDoneDrawer
    Drawer,
    /// The done drawer's archived group header: a click selects it, a double-click folds or
    /// unfolds the group.
    ArchivedHeader,
    /// The ON DECK inbox group header: a click selects it, a double-click folds or unfolds
    /// the group.
    InboxHeader,
    /// A group sub-header inside a status section (its chrome row id): a click selects it,
    /// a double-click opens its board, or folds it when it opens nothing.
    GroupHeader(Uuid),
    /// The header's `group: …` control: opens the group picker.
    NavGroup,
    /// The header's `sort: …` control: opens the sort picker.
    NavSort,
    /// One painted row of the open palette, indexed exactly as
    /// `BoardModel::visible_commands()` orders them, so a click resolves straight to that
    /// command's own intent ( residual: mapped through the model's command list, never
    /// a fixed table, the same discipline `Verb` already follows).
    Command(usize),
    /// One painted row of the open project-scope dropdown, indexed exactly as
    /// `BoardModel::project_options()` orders them.
    ProjectOption(usize),
    /// One painted row of an open searchable list picker (thread filter / View),
    /// indexed in the visible (filtered) order.
    ListPickerOption(usize),
    /// One painted tab of the project picker's tab row.
    PickerTab(crate::ui::board::PickerTab),
    /// One painted tab of the Filter / View list picker's tab row.
    ListPickerTab(crate::ui::board::FilterTab),
    /// One option line of a decision card, by its place in the card's option list.
    CleanupOption(usize),
    /// The open help card's full-frame dismiss hit. The card's own chrome and searchable
    /// body shadow it, so only a click on the visible board behind the card closes Help.
    HelpDismiss,
    /// Shared-form title row. A click focuses Title without recreating the form.
    FormTitle,
    /// One painted shared-form Notes row. Any row focuses Notes; its index keeps the hit-map
    /// tied to the cursor-windowed row the renderer actually painted.
    FormNotes(usize),
    /// Shared-form scope row. A click opens the pending scope dropdown, never cycles scope.
    FormScope,
    /// Shared-form assignee portion of the task-page footer.
    FormAssignee,
    /// Shared-form dispatch base portion of the task-page footer.
    FormBase,
    /// Shared-form `after` portion of the task-page footer.
    FormAfter,
    /// Shared-form `due` portion of the task-page footer.
    FormDue,
    /// One number of the task-page footer's read-only `before T6, T7`: a click opens it.
    FooterBefore(u64),
    /// Shared-form thread portion of the task-page footer.
    FormThread,
    /// One painted steps step row on the open task page, indexed by the step's
    /// absolute position in the task's steps (storage order), whatever window
    /// scroll painted it — the same absolute-index discipline [`Command`] follows.
    /// A click moves the step cursor onto that step (AC-21): select, never toggle.
    Step(usize),
    /// The dim trailing task-page control that starts a new inline step.
    StepAdd,
    /// A closed block or review round on the PAPER TRAIL, by its index in `past_blocks`: a
    /// click selects it and expands or folds it.
    TrailRecord(usize),
    /// The PAPER TRAIL heading: a click expands or collapses the trail.
    TrailHeading,
    /// A review check on the task page's REVIEW section, by its index in the round: a click
    /// selects it and cycles it.
    PageCheck(usize),
    /// The REVIEW section's `N passed` line: a click shows or folds the passed checks.
    PassedFold,
    /// One painted option in a shared form footer dropdown, indexed into that field's choices.
    FormDropdownOption(usize),
    /// One cell of the board list's overflow scrollbar (track or thumb). The usize is the
    /// content offset that cell jumps the viewport to. Does not change selection or peek.
    ListScroll(usize),
    /// One cell of the task-page body scrollbar. The usize is the notes/steps offset.
    PageScroll(usize),
    /// The `ctrl+u undo` control inside the delete-recovery notice on the status line,
    /// positioned wherever [`paint_status_line`] actually put it -- which shifts with the
    /// deleted title's length and with whether a later message is composed after it --
    /// rather than a fixed column. Dispatches the same [`BoardIntent::Undo`] the `ctrl+u`
    /// key does; only painted (and so only ever pushed) while `model.input_mode()` is
    /// `Normal`, the one mode `map_board_mouse` reads this target in.
    ///
    /// [`BoardIntent::Undo`]: crate::ui::input::BoardIntent::Undo
    DeleteNoticeUndo,
    /// The command surface's own painted chrome -- its `command` header row, the query
    /// row, and the gap rows between command rows -- that is *not* one of its rows. A
    /// click here is deliberately inert (it neither runs a command nor dismisses the
    /// surface), matching the pre-rewrite behavior a click on the palette's own furniture
    /// had; only a click genuinely outside the whole surface closes it.
    CommandChrome,
    /// The shared modal card's `[x]` close control (Help / Palette / project-scope
    /// picker; [`paint_modal_card`]). Dismisses whatever overlay painted it -- the same
    /// effect the surface's own Esc/close route already has.
    ModalClose,
    /// The shared modal card's own chrome -- its border, title row, and footer rule +
    /// legend -- that is neither `ModalClose` nor the caller's own body hit. A click here
    /// is deliberately inert, the same rule `CommandChrome` already applies to the
    /// palette's pre-card furniture.
    ModalChrome,
}

/// One hit-testable region produced beside the paint.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct QueueHit {
    pub target: QueueHitTarget,
    pub area: Rect,
}

/// Fresh mouse hit-map for one frame (never reused across resize).
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct QueueHitMap {
    pub regions: Vec<QueueHit>,
    /// Rects the painters declared as copyable content (task rows, page title,
    /// notes, steps, drawer body, options). Text selection copies only cells
    /// inside these, so chrome — scrollbars, borders, verb bars, dividers — is
    /// excluded by construction.
    pub copyable: Vec<Rect>,
    /// Furthest help-card scroll the painted frame could show, when the card was up.
    /// The reducer clamps with it so the offset never runs past the last page.
    pub help_max_scroll: Option<usize>,
    /// Furthest cleanup-card scroll the painted frame could show, when the card was up.
    pub cleanup_max_scroll: Option<usize>,
    /// Where the cleanup card's option lines sit among its scrollable rows, when it was up.
    pub cleanup_layout: Option<CleanupLayout>,
    /// Footer rectangle recorded by the painter, including any rows reserved for a bottom
    /// input. Mouse routing uses this instead of reconstructing a footer height.
    pub footer: Option<Rect>,
}

impl QueueHitMap {
    fn push(&mut self, target: QueueHitTarget, area: Rect) {
        if area.width > 0 && area.height > 0 {
            self.regions.push(QueueHit { target, area });
        }
    }

    /// Declare a rect as copyable content, beside the paint that drew it.
    pub fn push_copyable(&mut self, area: Rect) {
        if area.width > 0 && area.height > 0 {
            self.copyable.push(area);
        }
    }

    fn translate_and_clip(&mut self, area: Rect) {
        for hit in &mut self.regions {
            hit.area = local_rect(area, hit.area);
        }
        self.regions
            .retain(|hit| hit.area.width > 0 && hit.area.height > 0);
        for copyable in &mut self.copyable {
            *copyable = local_rect(area, *copyable);
        }
        self.copyable
            .retain(|copyable| copyable.width > 0 && copyable.height > 0);
        if let Some(footer) = self.footer {
            let footer = local_rect(area, footer);
            self.footer = (footer.width > 0 && footer.height > 0).then_some(footer);
        }
    }
}

fn clipped_area(area: Rect, frame: Rect) -> Rect {
    let x = area.x.max(frame.x);
    let y = area.y.max(frame.y);
    let right = u32::from(area.x)
        .saturating_add(u32::from(area.width))
        .min(u32::from(frame.x).saturating_add(u32::from(frame.width)));
    let bottom = u32::from(area.y)
        .saturating_add(u32::from(area.height))
        .min(u32::from(frame.y).saturating_add(u32::from(frame.height)));
    Rect::new(
        x,
        y,
        u16::try_from(right.saturating_sub(u32::from(x))).unwrap_or(0),
        u16::try_from(bottom.saturating_sub(u32::from(y))).unwrap_or(0),
    )
}

fn local_rect(area: Rect, local: Rect) -> Rect {
    let x = local.x.min(area.width);
    let y = local.y.min(area.height);
    Rect::new(
        area.x.saturating_add(x),
        area.y.saturating_add(y),
        local.width.min(area.width.saturating_sub(x)),
        local.height.min(area.height.saturating_sub(y)),
    )
}

/// The glyph a review check paints with: open `○`, passed `✓`, failed `✗`.
pub fn check_glyph(state: crate::domain::CheckState) -> &'static str {
    match state {
        crate::domain::CheckState::Open => "○",
        crate::domain::CheckState::Passed => "✓",
        crate::domain::CheckState::Failed => "✗",
    }
}

/// Status glyph for a human status (the: static; no agent spin).
pub fn status_glyph(status: HumanStatus) -> &'static str {
    match status {
        HumanStatus::Open => "◌",
        HumanStatus::Ready => "○",
        HumanStatus::Started => "●",
        HumanStatus::Blocked => "■",
        HumanStatus::Review => "▲",
        HumanStatus::Done => "✓",
    }
}

/// Glyph for a task blocked on another task or on something other than you.
pub const BLOCKED_ELSEWHERE_GLYPH: &str = "□";

/// Glyph for a task in review on an agent or on something other than you.
pub const REVIEW_ELSEWHERE_GLYPH: &str = "△";

/// Status glyph derived only from durable task state. `tasks` is the board's task slice: a
/// block on a task that is done or gone waits on you again, so it paints like one on you.
pub fn task_status_glyph(task: &Task, tasks: &[Arc<Task>]) -> &'static str {
    use crate::ui::queue::{block_wait, BlockWait};
    let elsewhere = block_wait(task, tasks) == Some(BlockWait::Elsewhere);
    if task.status == HumanStatus::Blocked && elsewhere {
        BLOCKED_ELSEWHERE_GLYPH
    } else if task.status == HumanStatus::Review
        && elsewhere
        && task.block.as_ref().is_some_and(|block| block.is_review())
    {
        REVIEW_ELSEWHERE_GLYPH
    } else if task.status == HumanStatus::Started
        && task
            .dispatch
            .as_ref()
            .is_some_and(|dispatch| !dispatch.cleaned)
    {
        "◉"
    } else {
        status_glyph(task.status)
    }
}

/// Paint the the queue frame: selector, list, rule, status, verb bar.
///
/// Returns the hit-map recorded beside the paint, plus the list viewport offset
/// used this frame (`None` when the list was not painted).
pub fn draw_queue_frame(
    frame: &mut Frame<'_>,
    model: &QueueFrameModel<'_>,
    geo: &TierGeometry,
    surface: Rect,
) -> (QueueHitMap, Option<(usize, usize)>) {
    draw_queue_frame_impl(frame, model, geo, surface, false, true, true, None)
}

/// Paint a queue column without its navigation strip or footer. Wide project previews use this
/// to keep the right seat's board chrome inside the shared frame owned by the outer board.
pub fn draw_queue_frame_without_selector(
    frame: &mut Frame<'_>,
    model: &QueueFrameModel<'_>,
    geo: &TierGeometry,
    surface: Rect,
) -> (QueueHitMap, Option<(usize, usize)>) {
    draw_queue_frame_impl(frame, model, geo, surface, false, false, false, None)
}

/// Paint a project preview column with its project name in the selector slot.
///
/// The preview has no navigation tabs of its own, but the reserved top row still names the
/// project whose board is visible. `bold` is used for the live Rail seat and omitted for the
/// dim Split preview.
pub fn draw_project_preview_frame(
    frame: &mut Frame<'_>,
    model: &QueueFrameModel<'_>,
    geo: &TierGeometry,
    surface: Rect,
    project_name: &str,
    bold: bool,
) -> (QueueHitMap, Option<(usize, usize)>) {
    draw_queue_frame_impl(
        frame,
        model,
        geo,
        surface,
        false,
        false,
        false,
        Some((project_name, bold)),
    )
}

/// The preview column's one header row: the project name, then the same group, sort and
/// thread filter controls as a project board's selector row, right-aligned. The name
/// yields room first (down to a short stub); then controls at their defaults drop, and
/// only after them non-default ones from the left, the filter last.
fn paint_project_preview_header(
    frame: &mut Frame<'_>,
    model: &QueueFrameModel<'_>,
    geo: &TierGeometry,
    surface: Rect,
    project_name: &str,
    bold: bool,
    hits: &mut QueueHitMap,
) {
    const NAME_FLOOR: usize = 8;
    let Some(row) = geo.selector_row else {
        return;
    };
    let width = geo.row_width as usize;
    let name = format!(" {project_name} ");
    let room = width.saturating_sub(display_width(&name).min(NAME_FLOOR + 2));
    let controls = fitted_controls(model, room);
    let name_room = width
        .saturating_sub(controls_width(&controls))
        .max(NAME_FLOOR.min(width));
    let shown = present_line(&name, name_room);
    let style = if bold { style_bold() } else { style_dim() };
    let left_width = display_width(&shown);
    let mut spans = vec![Span::styled(shown, style)];
    let mut regions = Vec::new();
    push_selector_controls(&mut spans, &mut regions, controls, left_width, width);
    put_line(
        frame,
        surface,
        row,
        geo.row_width,
        &bound_line(Line::from(spans), width),
    );
    for (target, x, w) in regions {
        hits.push(target, Rect::new(x, row, w, 1));
    }
}

/// Paint the stage G rail: the board list at rail width (the done drawer and archived fold
/// as on the board), no meta column, wrapped titles with a four-cell continuation indent,
/// and every cell dimmed. The selected row paints a selection arrow beside its status glyph, without reverse video. `geo` is a footer-less column
/// geometry ([`crate::ui::tier::resolve_column`]); the shared footer paints separately.
pub fn draw_rail_frame(
    frame: &mut Frame<'_>,
    model: &QueueFrameModel<'_>,
    geo: &TierGeometry,
    surface: Rect,
) -> QueueHitMap {
    let (hits, _) = draw_queue_frame_impl(frame, model, geo, surface, true, true, true, None);
    let surface = clipped_area(surface, frame.area());
    let buffer = frame.buffer_mut();
    for y in surface.top()..surface.bottom() {
        for x in surface.left()..surface.right() {
            let cell = &mut buffer[(x, y)];
            // `set_style` can only add bits, so assign the modifier set directly: the rail
            // is dim everywhere and never bold.
            cell.modifier = cell
                .modifier
                .difference(Modifier::BOLD)
                .union(Modifier::DIM);
        }
    }
    hits
}

/// Paint only the shared footer (rule, status, verb bar) of a wide frame across `surface`.
///
/// `model.overlay` names the surface that owns the footer this frame: a bottom input paints
/// on the status row, a modal card blanks the verb bar, and the palette's query row lands
/// here rather than inside its column. `hint` is the dim stage crumb on the status row.
pub fn draw_queue_footer(
    frame: &mut Frame<'_>,
    model: &QueueFrameModel<'_>,
    geo: &TierGeometry,
    surface: Rect,
    hint: Option<StatusHint<'_>>,
) -> QueueHitMap {
    let surface = clipped_area(surface, frame.area());
    let mut hits = QueueHitMap::default();
    if geo.row_width == 0 || geo.height == 0 {
        return hits;
    }
    paint_footer(frame, model, geo, surface, &mut hits, hint, true, 0);
    hits.translate_and_clip(surface);
    hits
}

/// Title cells available in the wide task-column header: the width past the lead (pad,
/// glyph, pad, identifier, identifier gap), the one-cell gap, and the state slot as painted
/// (trailing pad included). The builder windows the edited draft to exactly this room and
/// the painter caps at the same room, so the caret can never be truncated.
pub fn task_header_title_room(width: usize, glyph_w: usize, id_w: usize, state_w: usize) -> usize {
    let id_gap = usize::from(id_w > 0);
    let lead = 1 + glyph_w + 1 + id_w + id_gap;
    width
        .saturating_sub(lead)
        .saturating_sub(1)
        .saturating_sub(state_w)
}

/// Two-row header of the wide task column: `● T12 title … started · tsk` on the selector
/// row, then a full-width dash rule on the row under it.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct TaskColumnHeader<'a> {
    /// Status glyph (`●`, `○`, …) restored before the identifier.
    pub glyph: &'a str,
    /// Dim `T<number>` prefix on a persisted task; drafts have none.
    pub identifier: Option<&'a str>,
    /// Task the identifier copies, for its hit region.
    pub identifier_task: Option<Uuid>,
    /// Title text (the draft, windowed, while the title is being edited).
    pub title: &'a str,
    /// Caret column inside `title` while the title editor is active.
    pub title_cursor_col: Option<u16>,
    /// Right state slot: `status · project`, `editing <field>`, or `unsaved`.
    pub state: &'a str,
    /// BOLD in the task-owned stages, DIM for the stage A preview.
    pub bold: bool,
}

/// Paint the wide task column: the title header on the selector row with a dash rule on the
/// row under it, then the task page body (or the empty-pane hint), then any modal card the
/// column hosts. The overlay in `model` is the column's own content ([`QueueOverlay::TaskPage`]
/// or [`QueueOverlay::None`] when there is no task); `header` is `None` exactly then too.
pub fn draw_task_column(
    frame: &mut Frame<'_>,
    model: &QueueFrameModel<'_>,
    geo: &TierGeometry,
    surface: Rect,
    header: Option<TaskColumnHeader<'_>>,
    modal: Option<&QueueOverlay<'_>>,
) -> QueueHitMap {
    let surface = clipped_area(surface, frame.area());
    let mut hits = QueueHitMap::default();
    let width = geo.row_width;
    if width == 0 || geo.height == 0 {
        return hits;
    }
    clear_area(frame.buffer_mut(), surface);
    let lay = task_column_layout(geo);
    let header_row = lay.title_y;
    let weight = |bold: bool| if bold { style_bold() } else { style_dim() };
    let rule_y = header_row.saturating_add(1);
    match header {
        Some(header) => {
            // Title row: glyph, identifier, title, and the right state slot. The dash rule
            // lives on the row under it, and the body starts below that.
            let state = format!("{} ", header.state);
            let state_w = display_width(&state);
            let glyph_w = display_width(header.glyph);
            let identifier = header.identifier.unwrap_or_default();
            let identifier_gap = if identifier.is_empty() { "" } else { " " };
            let lead_w =
                1 + glyph_w + 1 + display_width(identifier) + display_width(identifier_gap);
            // Chrome cap, not task text: the title yields to one gap cell and the state.
            let title_room =
                task_header_title_room(width as usize, glyph_w, display_width(identifier), state_w);
            let title = present_line(header.title, title_room);
            let title_w = display_width(&title);
            let pad_w = (width as usize).saturating_sub(lead_w + title_w + state_w);
            let spans = vec![
                Span::styled(" ".to_string(), style_plain()),
                Span::styled(header.glyph.to_string(), weight(header.bold)),
                Span::styled(" ".to_string(), weight(header.bold)),
                Span::styled(identifier.to_string(), style_dim()),
                Span::styled(identifier_gap.to_string(), weight(header.bold)),
                Span::styled(title.clone(), weight(header.bold)),
                Span::styled(" ".repeat(pad_w), style_plain()),
                Span::styled(state, style_dim()),
            ];
            put_line(
                frame,
                surface,
                header_row,
                width,
                &bound_line(Line::from(spans), width as usize),
            );
            if rule_y < lay.bottom {
                put_line(frame, surface, rule_y, width, &paint_rule_row(width));
            }
            // Same order as the single-pane page: the full-row title hit first, then the
            // `T<n>` copy hit and the copyable title cells over it. `hit_at` resolves newest
            // first, so the narrower hits must be pushed last or the title row shadows them.
            hits.push(
                QueueHitTarget::FormTitle,
                Rect::new(0, header_row, width, 1),
            );
            if let (Some(task), false) = (header.identifier_task, identifier.is_empty()) {
                hits.push(
                    QueueHitTarget::TaskNumber(task),
                    Rect::new(
                        u16::try_from(1 + glyph_w + 1).unwrap_or(u16::MAX),
                        header_row,
                        u16::try_from(display_width(identifier)).unwrap_or(u16::MAX),
                        1,
                    ),
                );
            }
            let title_x = u16::try_from(lead_w).unwrap_or(u16::MAX);
            if title_w > 0 {
                hits.push_copyable(Rect::new(
                    title_x,
                    header_row,
                    u16::try_from(title_w).unwrap_or(u16::MAX),
                    1,
                ));
            }
            if let Some(col) = header.title_cursor_col {
                place_edit_cursor_at(
                    frame,
                    local_rect(
                        surface,
                        Rect::new(title_x, header_row, width.saturating_sub(title_x), 1),
                    ),
                    0,
                    col.min(width.saturating_sub(title_x).saturating_sub(1)),
                );
            }
        }
        None => {
            put_line(
                frame,
                surface,
                header_row,
                width,
                &bound_line(
                    Line::from(Span::styled(" no task".to_string(), style_dim())),
                    width as usize,
                ),
            );
            if rule_y < lay.bottom {
                put_line(frame, surface, rule_y, width, &paint_rule_row(width));
            }
            if lay.notes_y < lay.bottom {
                put_line(
                    frame,
                    surface,
                    lay.notes_y,
                    width,
                    &paint_bounded_line("  select a task to preview it here", width, style_dim()),
                );
            }
        }
    }
    if let QueueOverlay::TaskPage {
        ref header_rows,
        ref header_identifier,
        header_identifier_task,
        ref title_cursor,
        status_word,
        ref notes_rows,
        notes_cursor,
        more_lines,
        ref step_views,
        stored_step_count,
        step_cursor,
        step_add_selected,
        step_scroll,
        step_marked,
        ref inline_step_editor,
        ref block_rows,
        block_cursor,
        ref trail_rows,
        bottom_input: _,
        ref meta,
        meta_assignee_x,
        meta_assignee_width,
        meta_base_x,
        meta_base_width,
        meta_scope_x,
        meta_scope_width,
        thread_slot_width,
        focus,
        scope_dropdown,
    } = model.overlay
    {
        let page_layout = paint_task_page(
            frame,
            geo,
            surface,
            header_rows,
            header_identifier.as_deref(),
            header_identifier_task,
            *title_cursor,
            status_word,
            notes_rows,
            notes_cursor,
            more_lines,
            step_views,
            stored_step_count,
            step_cursor,
            step_add_selected,
            step_scroll,
            step_marked,
            inline_step_editor.as_ref(),
            block_rows,
            block_cursor,
            trail_rows,
            meta,
            meta_assignee_x,
            meta_assignee_width,
            meta_base_x,
            meta_base_width,
            meta_scope_x,
            meta_scope_width,
            thread_slot_width,
            focus,
            bottom_input_slot(&model.overlay).is_some(),
            true,
            &mut hits,
        );
        if let (Some(dropdown), Some(lay)) = (scope_dropdown, page_layout) {
            paint_page_form_dropdown(frame, geo, surface, dropdown, &lay, meta, &mut hits);
        }
    }
    if let Some(modal) = modal {
        paint_overlay(frame, modal, geo, surface, &mut hits);
    }
    hits.translate_and_clip(surface);
    hits
}

/// Whether this overlay paints a shared bottom input on the status row.
pub fn has_bottom_input(overlay: &QueueOverlay<'_>) -> bool {
    bottom_input_slot(overlay).is_some()
}

/// Dim right-aligned stage crumb and key hints on the wide status row.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct StatusHint<'a> {
    /// `board ▸ task` style crumb, dropped first when the row is short.
    pub crumb: Option<&'a str>,
    /// The stage keys that apply right now, dropped after the crumb.
    pub keys: &'a str,
}

#[allow(clippy::too_many_arguments)]
fn draw_queue_frame_impl(
    frame: &mut Frame<'_>,
    model: &QueueFrameModel<'_>,
    geo: &TierGeometry,
    surface: Rect,
    rail: bool,
    selector: bool,
    footer: bool,
    project_header: Option<(&str, bool)>,
) -> (QueueHitMap, Option<(usize, usize)>) {
    let surface = clipped_area(surface, frame.area());
    let input_slot_geo = bottom_input_slot_geometry(*geo, &model.overlay);
    let mut selector_geo = input_slot_geo;
    if selector
        && selector_chip_wraps(model, selector_geo.row_width)
        && selector_geo.viewport_height > 0
    {
        // A wrapped control gets one blank row between it and the tabs, then as many rows
        // as its label wraps to (a thread and an assignee may each take one).
        let rows = selector_chip_rows(model, selector_geo.row_width).len() as u16;
        let reserve = rows
            .saturating_add(1)
            .min(selector_geo.viewport_height.saturating_sub(1).max(2));
        selector_geo.viewport_top = selector_geo.viewport_top.saturating_add(reserve);
        selector_geo.viewport_height = selector_geo.viewport_height.saturating_sub(reserve);
    }
    let mut context_extra = 0;
    if footer {
        // An idle status context that wraps takes its extra rows from the list's bottom.
        let extra = idle_context_extra_rows(model, &selector_geo);
        context_extra = extra;
        selector_geo.viewport_height = selector_geo.viewport_height.saturating_sub(extra);
        selector_geo.rule_row = selector_geo.rule_row.map(|row| row.saturating_sub(extra));
        selector_geo.status_row = selector_geo.status_row.map(|row| row.saturating_sub(extra));
    }
    let geo = &selector_geo;
    let mut hits = QueueHitMap::default();
    let mut painted_list_scroll = None;
    let width = geo.row_width;
    let height = geo.height;
    if width == 0 || height == 0 {
        return (hits, None);
    }

    // Clear the surface so leftover cells never leak chrome between sizes.
    let full = local_rect(surface, Rect::new(0, 0, width, height));
    paint_paragraph(frame.buffer_mut(), full, Line::from(""), Style::default());

    // The task page owns the whole surface above the bottom chrome: the selector row stays
    // hidden while it is open (list navigation does not apply to a single-task surface).
    let page_active = matches!(model.overlay, QueueOverlay::TaskPage { .. });
    if selector {
        if let Some(row) = geo.selector_row {
            if !page_active {
                let (line, regions) = paint_selector_row(model, geo);
                put_line(frame, surface, row, width, &line);
                for (target, x, w) in regions {
                    hits.push(target, Rect::new(x, row, w, 1));
                }
                if selector_chip_wraps(model, width) {
                    let limit = geo.viewport_top.min(geo.rule_row.unwrap_or(geo.height));
                    for (index, (chip, regions)) in
                        paint_selector_chip(model, width).into_iter().enumerate()
                    {
                        let chip_row = row.saturating_add(2 + index as u16);
                        if chip_row >= limit {
                            break;
                        }
                        put_line(frame, surface, chip_row, width, &chip);
                        for (target, x, w) in regions {
                            hits.push(target, Rect::new(x, chip_row, w, 1));
                        }
                    }
                }
            }
        }
    }

    // Task pages replace the viewport entirely. Accordion detail remains inline, so its task
    // rows stay interactive in both tiers.
    let base_list_interactive = true;

    if geo.viewport_height > 0 && !page_active {
        // First pass measures overflow at the full row width; when a scrollbar is
        // needed, rebuild at the narrowed content width so wrapped titles and the
        // thumb share one consistent row count.
        // Rows are counted for the whole list but built only where the viewport lands.
        let deferred = std::cell::RefCell::new(Vec::new());
        let deferring = (!full_list_build()).then_some(&deferred);
        let links = FrameLinks::build(model.tasks);
        let (mut list_rows, mut anchor_last_idx, mut selected_idx, mut reply_caret) =
            build_list_rows(model, &links, geo, rail, deferring);
        let top = geo.viewport_top;
        let viewport_h = geo.viewport_height as usize;
        let (_, provisional_track) =
            scrollbar::split_for_scrollbar(0, top, width, geo.viewport_height, list_rows.len());
        let list_geo = if provisional_track.is_some() {
            let narrowed =
                geo.with_row_width(width.saturating_sub(scrollbar::SCROLLBAR_RESERVE_COLS));
            deferred.borrow_mut().clear();
            let rebuilt = build_list_rows(model, &links, &narrowed, rail, deferring);
            list_rows = rebuilt.0;
            anchor_last_idx = rebuilt.1;
            selected_idx = rebuilt.2;
            reply_caret = rebuilt.3;
            narrowed
        } else {
            *geo
        };
        let content_width = list_geo.row_width;
        let (_, track) =
            scrollbar::split_for_scrollbar(0, top, width, geo.viewport_height, list_rows.len());
        // Row click and scrollbar drag persist list_scroll and leave the viewport
        // where it is. Keyboard selection sets follow_list so a row that walked
        // off-screen is nudged back, without parking the peek at the bottom.
        let follow_idx = anchor_last_idx.or(selected_idx);
        let has_headers = list_rows.iter().any(ListRow::is_sticky_header);
        let min_content = if has_headers {
            viewport_h.saturating_sub(2).max(1)
        } else {
            viewport_h
        };
        let max_scroll = list_rows.len().saturating_sub(min_content);
        let mut scroll = model.list_scroll.min(max_scroll);
        // While the inline reply box owns input its caret is the pin, whatever the follow
        // flag says: typing never edits text scrolled out of view.
        if model.follow_list || reply_caret.is_some() {
            let pin = if let Some((row, _)) = reply_caret {
                Some(row)
            } else if model.detail_open.is_some() && model.detail_open == model.selection_id {
                selected_idx
            } else {
                follow_idx
            };
            if let Some(idx) = pin {
                let visible_h = viewport_h
                    .saturating_sub(header_chrome_rows(&list_rows, scroll))
                    .max(1);
                if idx < scroll {
                    scroll = idx;
                } else if idx >= scroll.saturating_add(visible_h) {
                    scroll = idx
                        .saturating_add(1)
                        .saturating_sub(min_content)
                        .min(max_scroll);
                }
            }
            // The pin keeps the selected task's tail (live line, peek) in view when it fits;
            // when the whole row cannot fit, its head (the `▸` title line) wins.
            if let (None, Some(head)) = (reply_caret, pinned_head(&list_rows, pin)) {
                scroll = scroll.min(head);
            }
        }
        let sticky = sticky_header_at(&list_rows, scroll);
        let first_is_header = list_rows.get(scroll).is_some_and(ListRow::is_sticky_header);
        let mut y = top;
        if sticky.is_some() || first_is_header {
            put_line(frame, surface, y, content_width, &Line::from(""));
            y = y.saturating_add(1);
        }
        if let Some(header_idx) = sticky {
            paint_list_row(
                frame,
                surface,
                &mut hits,
                &list_rows[header_idx],
                y,
                content_width,
                base_list_interactive,
            );
            y = y.saturating_add(1);
        }
        let content_h = viewport_h.saturating_sub((y - top) as usize);
        build_deferred_rows(
            model,
            &links,
            &list_geo,
            rail,
            &mut list_rows,
            &deferred.borrow(),
            scroll..scroll.saturating_add(content_h),
        );
        for (offset, list_row) in list_rows.iter().skip(scroll).take(content_h).enumerate() {
            paint_list_row(
                frame,
                surface,
                &mut hits,
                list_row,
                y.saturating_add(offset as u16),
                content_width,
                base_list_interactive,
            );
        }
        if let Some((row, column)) = reply_caret {
            if row >= scroll && row < scroll + content_h {
                let screen_y = y.saturating_add((row - scroll) as u16);
                crate::ui::edit::place_edit_cursor(
                    frame,
                    Rect::new(
                        surface.x,
                        surface.y.saturating_add(screen_y),
                        content_width,
                        1,
                    ),
                    column,
                );
            }
        }
        if let Some(track) = track {
            let total = list_rows.len();
            scrollbar::paint(frame, local_rect(surface, track), scroll, total);
            if base_list_interactive {
                let zone = scrollbar::grab_zone(track);
                for row in 0..track.height {
                    let jump = scrollbar::click_to_offset(row, track.height, total, min_content);
                    hits.push(
                        QueueHitTarget::ListScroll(jump),
                        Rect::new(zone.x, track.y.saturating_add(row), zone.width, 1),
                    );
                }
            }
        }
        painted_list_scroll = Some((scroll, max_scroll));
    }

    if footer {
        paint_footer(
            frame,
            model,
            geo,
            surface,
            &mut hits,
            None,
            false,
            context_extra,
        );
    }

    if let Some((project_name, bold)) = project_header {
        paint_project_preview_header(frame, model, geo, surface, project_name, bold, &mut hits);
    }

    paint_overlay(frame, &model.overlay, geo, surface, &mut hits);
    hits.translate_and_clip(surface);

    (hits, painted_list_scroll)
}

/// Rule, status and verb rows. `shared` marks the wide footer, which also owns the palette
/// query row its column can no longer paint.
#[allow(clippy::too_many_arguments)]
fn paint_footer(
    frame: &mut Frame<'_>,
    model: &QueueFrameModel<'_>,
    geo: &TierGeometry,
    surface: Rect,
    hits: &mut QueueHitMap,
    hint: Option<StatusHint<'_>>,
    shared: bool,
    // Rows reserved above the status row for a wrapped idle context.
    context_extra: u16,
) {
    let width = geo.row_width;
    let footer_top = [geo.rule_row, geo.status_row, geo.verb_row]
        .into_iter()
        .flatten()
        .min()
        .unwrap_or(geo.height);
    if footer_top < geo.height {
        hits.footer = Some(Rect::new(
            0,
            footer_top,
            width,
            geo.height.saturating_sub(footer_top),
        ));
    }
    if let Some(row) = geo.rule_row {
        put_line(frame, surface, row, width, &paint_rule_row(width));
    }

    if let Some(row) = geo.status_row {
        if let Some(input) = bottom_input_slot(&model.overlay) {
            // Every slot has the same reserved row above the cursor line. A surface
            // can use it for a contextual refusal without replacing its input.
            if let Some(message_row) = row
                .checked_sub(1)
                .filter(|message_row| geo.rule_row.is_some_and(|rule_row| *message_row > rule_row))
            {
                if let Some(message) = input.message {
                    paint_bottom_input_message(frame, surface, message_row, width, message);
                } else {
                    // The reserved row carries the input's context while no refusal claims
                    // it: the selected project's path under a search, the destination of a
                    // quick-add draft. Keys stay on the verb row.
                    let context = match &model.overlay {
                        QueueOverlay::Search { .. } if model.projects_index => {
                            Some(index_selected_path(model))
                        }
                        QueueOverlay::QuickAdd {
                            destination,
                            recovery: false,
                            ..
                        } if input.above_rows.is_empty() => Some(format!(" add to {destination}")),
                        _ => None,
                    };
                    if let Some(context) = context {
                        put_line(
                            frame,
                            surface,
                            message_row,
                            width,
                            &paint_bounded_line(&context, width, style_dim()),
                        );
                    }
                }
            }
            paint_bottom_input_slot(frame, surface, row, width, input);
            match model.overlay {
                QueueOverlay::QuickAdd { .. } => {
                    hits.push(QueueHitTarget::QuickAddInput, Rect::new(0, row, width, 1));
                }
                QueueOverlay::Search { .. } => {
                    hits.push(QueueHitTarget::Search, Rect::new(0, row, width, 1));
                }
                _ => {}
            }
        } else {
            let mut idle = idle_context(model);
            // A wrapped idle context fills the rows reserved above the status line; its
            // last row keeps the status line's hint. A status message takes the status row
            // and leaves the reserved rows blank, so the list never changes height with it.
            if context_extra > 0 && model.status_message.is_none() {
                let mut rows = idle_context_rows(&idle, width);
                let reserved = context_extra as usize;
                // Rows sit bottom-aligned on the status row: a context shorter than the
                // reservation (another index row's longer path set it) leaves blanks above.
                let last = rows.pop().unwrap_or_default();
                let overflow = rows.len().saturating_sub(reserved);
                let rest: Vec<String> = rows.drain(rows.len() - overflow..).collect();
                let lead = reserved - rows.len();
                for (index, text) in rows.into_iter().enumerate() {
                    put_line(
                        frame,
                        surface,
                        row + (lead + index) as u16,
                        width,
                        &paint_bounded_line(&text, width, style_dim()),
                    );
                }
                // Only a frame too short to reserve every row joins the leftovers onto the
                // status line, which bounds them.
                idle = rest.concat() + &last;
            }
            let row = row + context_extra;
            let (line, undo_hit) = paint_status_line(
                model.status_message,
                model.status_undo_offset,
                model.status_undo_width,
                &idle,
                width,
                hint,
            );
            put_line(frame, surface, row, width, &line);
            if let Some((x, w)) = undo_hit {
                hits.push(QueueHitTarget::DeleteNoticeUndo, Rect::new(x, row, w, 1));
            }
            if shared {
                if let QueueOverlay::Palette { query, .. } = &model.overlay {
                    paint_palette_query(frame, surface, row, width, query, hits);
                }
            }
        }
    }

    if let Some(row) = geo.verb_row {
        let budget = geo.verb_bar_entry_budget as usize;
        let verb_items = match &model.overlay {
            // The modal card painted for each of these owns its own footer legend now;
            // the board's verb bar stays blank underneath it.
            QueueOverlay::Palette { .. }
            | QueueOverlay::Help { .. }
            | QueueOverlay::BlockCard(_)
            | QueueOverlay::CleanupConfirm { .. }
            | QueueOverlay::ScopeDropdown { .. }
            | QueueOverlay::AfterPicker(_) => &[],
            QueueOverlay::QuickAdd { recovery, .. } if *recovery => &[],
            QueueOverlay::QuickAdd { .. } => QUICK_ADD_VERBS,
            QueueOverlay::Search { .. } => model.verb_items,
            // The page's field edits keep the form legends; its view mode reads the
            // model-computed page verbs (status-dependent, like the board row's own).
            QueueOverlay::TaskPage {
                focus,
                scope_dropdown,
                ..
            } => match focus {
                Some(focus) => form_verb_items(*focus, scope_dropdown.is_some()),
                None => model.verb_items,
            },
            // Retained only for direct renderer fixtures. Live task edits use TaskForm.
            QueueOverlay::EditTitle { .. } => EDIT_TITLE_VERBS,
            QueueOverlay::EditNotes { .. } => EDIT_NOTES_VERBS,
            QueueOverlay::None => model.verb_items,
        };
        let prefix_verbs = matches!(
            model.overlay,
            QueueOverlay::None | QueueOverlay::TaskPage { focus: None, .. },
        );
        // Save recovery owns this row with its refusal. A wrapped quick-add draft also
        // takes the reserved row above the input for its own continuation, so its refusal
        // moves down here rather than vanishing.
        let quick_add_message = match &model.overlay {
            QueueOverlay::QuickAdd { recovery: true, .. } => model.status_message,
            QueueOverlay::QuickAdd { input, .. } if !input.above_rows.is_empty() => {
                input.refusal.or(model.status_message)
            }
            _ => None,
        };
        if matches!(
            &model.overlay,
            QueueOverlay::QuickAdd { recovery: true, .. }
        ) || quick_add_message.is_some()
        {
            if let Some(message) = quick_add_message {
                paint_bottom_input_message(frame, surface, row, width, message);
            }
            // The row is a notice while the message holds it: a click there is inert, it
            // must not read as an outside click that discards the draft.
            hits.push(QueueHitTarget::ModalChrome, Rect::new(0, row, width, 1));
        } else {
            let (line, verb_hits) = paint_verb_bar(verb_items, budget, width, prefix_verbs);
            put_line(frame, surface, row, width, &line);
            for (index, x, w) in verb_hits {
                hits.push(QueueHitTarget::Verb(index), Rect::new(x, row, w, 1));
            }
        }
    }
}

/// Reserve breathing room around a shared bottom input by taking two rows from the list.
///
/// At the 40×10 operating floor this leaves four list rows, so both blank rows remain. On
/// shorter frames with fewer than two viewport rows we retain the ordinary compact geometry:
/// functional chrome wins over decorative spacing.
fn bottom_input_slot_geometry(geo: TierGeometry, overlay: &QueueOverlay<'_>) -> TierGeometry {
    bottom_input_geometry(geo, bottom_input_slot(overlay).is_some())
}

/// Return the frame geometry after reserving a shared bottom input slot. Payload
/// builders use this too, so their wrapped content has the same row budget as the
/// renderer that eventually paints it.
pub(crate) fn bottom_input_geometry(mut geo: TierGeometry, active: bool) -> TierGeometry {
    if !active || geo.viewport_height < 2 {
        return geo;
    }

    geo.viewport_height -= 2;
    geo.rule_row = geo.rule_row.map(|row| row.saturating_sub(2));
    geo.status_row = geo.status_row.map(|row| row.saturating_sub(1));
    geo
}

/// Extract the input supplied by either current user of the shared bottom slot.
/// Keeping this seam beside the geometry prevents a new capture surface from
/// accidentally reserving rows differently from the line it paints.
fn bottom_input_slot<'a>(overlay: &'a QueueOverlay<'a>) -> Option<&'a BottomInputSlot<'a>> {
    match overlay {
        QueueOverlay::QuickAdd { input, .. } | QueueOverlay::Search { input } => Some(input),
        QueueOverlay::TaskPage { bottom_input, .. } => bottom_input.as_ref(),
        _ => None,
    }
}

pub(crate) const QUICK_ADD_VERBS: &[VerbEntry<'static>] = &[
    VerbEntry {
        key: "enter",
        label: "add",
        shed: 0,
    },
    VerbEntry {
        key: "tab",
        label: "notes",
        shed: 1,
    },
    VerbEntry {
        key: "esc",
        label: "close",
        shed: 0,
    },
];

/// Shared-form verb rows. The renderer and mouse mapper both read these exact arrays, so a
/// painted Save or Cancel control cannot promise a key route different from the one it sends.
const FORM_TITLE_VERBS: &[VerbEntry<'static>] = &[
    VerbEntry {
        key: "enter",
        label: "next",
        shed: 1,
    },
    VerbEntry {
        key: "shift+enter",
        label: "save",
        shed: 0,
    },
    VerbEntry {
        key: "esc",
        label: "cancel",
        shed: 0,
    },
];
/// Notes names its plain Enter too: it opens a line rather than saving (#204). It goes last so
/// a narrow pane clips the hint before the save and cancel routes.
const FORM_NOTES_VERBS: &[VerbEntry<'static>] = &[
    VerbEntry {
        key: "shift+enter",
        label: "save",
        shed: 0,
    },
    VerbEntry {
        key: "tab",
        label: "next",
        shed: 2,
    },
    VerbEntry {
        key: "esc",
        label: "cancel",
        shed: 0,
    },
    VerbEntry {
        key: "enter",
        label: "new line",
        shed: 1,
    },
];
const FORM_THREAD_VERBS: &[VerbEntry<'static>] = &[
    VerbEntry {
        key: "shift+enter",
        label: "save",
        shed: 0,
    },
    VerbEntry {
        key: "tab",
        label: "next",
        shed: 1,
    },
    VerbEntry {
        key: "esc",
        label: "cancel",
        shed: 0,
    },
];
const FORM_SCOPE_VERBS: &[VerbEntry<'static>] = &[
    VerbEntry {
        key: "enter",
        label: "choose",
        shed: 0,
    },
    VerbEntry {
        key: "space",
        label: "cycle",
        shed: 1,
    },
    VerbEntry {
        key: "esc",
        label: "cancel",
        shed: 0,
    },
];
const FORM_ASSIGNEE_VERBS: &[VerbEntry<'static>] = &[
    VerbEntry {
        key: "space/←→",
        label: "cycle",
        shed: 1,
    },
    VerbEntry {
        key: "enter",
        label: "choose",
        shed: 0,
    },
    VerbEntry {
        key: "esc",
        label: "cancel",
        shed: 0,
    },
];
const FORM_BASE_VERBS: &[VerbEntry<'static>] = &[
    VerbEntry {
        key: "enter",
        label: "choose",
        shed: 0,
    },
    VerbEntry {
        key: "esc",
        label: "cancel",
        shed: 0,
    },
];
const FORM_SCOPE_DROPDOWN_VERBS: &[VerbEntry<'static>] = &[
    VerbEntry {
        key: "↑↓",
        label: "move",
        shed: 1,
    },
    VerbEntry {
        key: "enter",
        label: "choose",
        shed: 0,
    },
    VerbEntry {
        key: "esc",
        label: "close",
        shed: 0,
    },
];

pub(crate) fn form_verb_items(
    focus: CaptureField,
    scope_dropdown_open: bool,
) -> &'static [VerbEntry<'static>] {
    if scope_dropdown_open {
        return FORM_SCOPE_DROPDOWN_VERBS;
    }
    match focus {
        CaptureField::Title => FORM_TITLE_VERBS,
        CaptureField::Notes => FORM_NOTES_VERBS,
        CaptureField::Thread | CaptureField::Due => FORM_THREAD_VERBS,
        CaptureField::Scope => FORM_SCOPE_VERBS,
        CaptureField::Assignee => FORM_ASSIGNEE_VERBS,
        CaptureField::Base | CaptureField::After => FORM_BASE_VERBS,
    }
}

/// Verb bar for the Title editor: one field, so Tab has nothing to move focus
/// between and Shift+Enter saves.
const EDIT_TITLE_VERBS: &[VerbEntry<'static>] = &[
    VerbEntry {
        key: "shift+enter",
        label: "save",
        shed: 0,
    },
    VerbEntry {
        key: "esc",
        label: "cancel",
        shed: 0,
    },
];

/// Verb bar for the Notes editor: plain Enter opens a line, so Shift+Enter saves. Tab stays
/// unbound.
const EDIT_NOTES_VERBS: &[VerbEntry<'static>] = &[
    VerbEntry {
        key: "shift+enter",
        label: "save",
        shed: 0,
    },
    VerbEntry {
        key: "esc",
        label: "cancel",
        shed: 0,
    },
    VerbEntry {
        key: "enter",
        label: "new line",
        shed: 1,
    },
];

/// Paint palette / help / scope dropdown over the base frame.
///
/// Standard: floating overlay. Compact: full-viewport takeover when height is tight.
fn paint_overlay(
    frame: &mut Frame<'_>,
    overlay: &QueueOverlay<'_>,
    geo: &TierGeometry,
    surface: Rect,
    hits: &mut QueueHitMap,
) {
    match overlay {
        QueueOverlay::None => {}
        QueueOverlay::Palette { query, commands } => {
            paint_palette_overlay(frame, geo, surface, query, commands, hits);
        }
        QueueOverlay::Help {
            query,
            lines,
            scroll,
        } => {
            paint_help_overlay(frame, geo, surface, query, lines, *scroll, hits);
        }
        QueueOverlay::BlockCard(card) => {
            paint_block_card(frame, geo, surface, card, hits);
        }
        QueueOverlay::CleanupConfirm {
            title,
            lines,
            scroll,
            follow,
        } => {
            paint_cleanup_card(
                frame,
                geo,
                surface,
                CleanupCard {
                    title,
                    lines,
                    scroll: *scroll,
                    follow: *follow,
                },
                hits,
            );
        }
        QueueOverlay::ScopeDropdown {
            options,
            selected,
            tabs,
            title,
            query,
            removable,
            editing,
        } => {
            let legend = if editing.is_some() {
                Some(PROJECT_TITLE_EDIT_FOOTER)
            } else {
                removable.then_some(ASSIGNEE_PERSON_FOOTER)
            };
            paint_scope_dropdown(
                frame,
                geo,
                surface,
                ScopeDropdownPaint {
                    options,
                    selected: *selected,
                    tabs: *tabs,
                    title_override: *title,
                    query: *query,
                    legend,
                    editing: *editing,
                },
                hits,
            );
        }
        QueueOverlay::AfterPicker(picker) => {
            paint_after_picker(frame, geo, surface, picker, hits);
        }
        QueueOverlay::EditTitle {
            ref draft,
            cursor_col,
        } => {
            paint_edit_title_overlay(frame, geo, surface, draft, *cursor_col);
        }
        QueueOverlay::EditNotes {
            ref rows,
            cursor_row,
            cursor_col,
        } => {
            paint_edit_notes_overlay(frame, geo, surface, rows, *cursor_row, *cursor_col);
        }
        QueueOverlay::QuickAdd { .. } | QueueOverlay::Search { .. } => {}
        QueueOverlay::TaskPage {
            ref header_rows,
            ref header_identifier,
            header_identifier_task,
            ref title_cursor,
            status_word,
            ref notes_rows,
            notes_cursor,
            more_lines,
            ref step_views,
            stored_step_count,
            step_cursor,
            step_add_selected,
            step_scroll,
            step_marked,
            ref inline_step_editor,
            ref block_rows,
            block_cursor,
            ref trail_rows,
            bottom_input: _,
            ref meta,
            meta_assignee_x,
            meta_assignee_width,
            meta_base_x,
            meta_base_width,
            meta_scope_x,
            meta_scope_width,
            thread_slot_width,
            focus,
            scope_dropdown,
        } => {
            let page_layout = paint_task_page(
                frame,
                geo,
                surface,
                header_rows,
                header_identifier.as_deref(),
                *header_identifier_task,
                *title_cursor,
                status_word,
                notes_rows,
                *notes_cursor,
                *more_lines,
                step_views,
                *stored_step_count,
                *step_cursor,
                *step_add_selected,
                *step_scroll,
                *step_marked,
                inline_step_editor.as_ref(),
                block_rows,
                *block_cursor,
                trail_rows,
                meta,
                *meta_assignee_x,
                *meta_assignee_width,
                *meta_base_x,
                *meta_base_width,
                *meta_scope_x,
                *meta_scope_width,
                *thread_slot_width,
                *focus,
                bottom_input_slot(overlay).is_some(),
                false,
                hits,
            );
            if let (Some(dropdown), Some(lay)) = (scope_dropdown, page_layout) {
                paint_page_form_dropdown(frame, geo, surface, *dropdown, &lay, meta, hits);
            }
        }
    }
}

fn clear_compact_takeover(frame: &mut Frame<'_>, geo: &TierGeometry, surface: Rect) {
    // `Clear` resets every cell in the region to a blank default cell. A `Paragraph::new("")`
    // does not: it only sets style over the area and writes no symbols, so it never erases
    // whatever the base list already painted underneath it. Compact is a full-viewport
    // takeover, so the whole viewport is cleared before the editor paints its own rows.
    if geo.tier == Tier::Compact && geo.viewport_height > 0 {
        let area = Rect::new(0, geo.viewport_top, geo.row_width, geo.viewport_height);
        clear_area(frame.buffer_mut(), local_rect(surface, area));
    }
}

fn paint_edit_title_overlay(
    frame: &mut Frame<'_>,
    geo: &TierGeometry,
    surface: Rect,
    draft: &str,
    cursor_col: u16,
) {
    let width = geo.row_width;
    let height = geo.height;
    if width == 0 || height == 0 {
        return;
    }
    clear_compact_takeover(frame, geo, surface);
    let y = geo.viewport_top;
    let label = "  title  ";
    let avail = editor_field_width(geo);
    // `draft` already carries the cursor-aware horizontal window computed by the board at
    // this exact width; `present_line` here is idempotent on a string already inside
    // `avail`, matching every other overlay's paint step.
    let shown = present_line(draft, avail);
    let text = format!("{}{}", label, shown);
    put_line(
        frame,
        surface,
        y,
        width,
        &paint_bounded_line(&text, width, style_bold()),
    );
    let region = Rect::new(
        (label.len() as u16).min(width.saturating_sub(1)),
        y,
        (avail as u16).min(width),
        1,
    );
    place_edit_cursor(
        frame,
        local_rect(surface, region),
        cursor_col.min(avail as u16),
    );
}

/// Paint full-width notes editor (standard or compact takeover).
fn paint_edit_notes_overlay(
    frame: &mut Frame<'_>,
    geo: &TierGeometry,
    surface: Rect,
    rows: &[String],
    cursor_row: u16,
    cursor_col: u16,
) {
    let width = geo.row_width;
    let height = geo.height;
    if width == 0 || height == 0 {
        return;
    }
    clear_compact_takeover(frame, geo, surface);
    let start_y = geo.viewport_top;
    // Bound by the takeover region, not just the frame height: an over-tall draft must not
    // paint into the rule or status rows below it.
    let limit_y = start_y.saturating_add(editor_row_budget(geo));
    let label = "  notes  ";
    let label_w = label.len() as u16;
    let avail = editor_field_width(geo);
    for (i, row) in rows.iter().enumerate() {
        let y = start_y.saturating_add(i as u16);
        if y >= height || y >= limit_y {
            break;
        }
        let pad = if i == 0 { "" } else { "         " };
        let body = present_line(row, avail);
        let text = if i == 0 {
            format!("{}{}", label, body)
        } else {
            format!("{}{}", pad, body)
        };
        put_line(
            frame,
            surface,
            y,
            width,
            &paint_bounded_line(&text, width, style_bold()),
        );
    }
    if !rows.is_empty() && start_y < limit_y {
        // The region spans every row actually painted above so `place_edit_cursor_at` can
        // clamp `cursor_row` inside it instead of the caret always landing on row 0 (N1).
        let painted_rows = (rows.len() as u16).min(height.saturating_sub(start_y));
        let painted_rows = painted_rows.min(limit_y.saturating_sub(start_y)).max(1);
        let region = Rect::new(
            label_w.min(width.saturating_sub(1)),
            start_y,
            (avail as u16).min(width),
            painted_rows,
        );
        place_edit_cursor_at(
            frame,
            local_rect(surface, region),
            cursor_row,
            cursor_col.min(avail as u16),
        );
    }
}

/// Shared centered mono modal card for `P` / `?` / `:` (help / command palette / project
/// scope): a bordered box with the title and `[x]` close control integrated into the top
/// border, an optional footer rule + dim key legend, and the board still visible behind
/// it (only the card's own rect is cleared and repainted).
///
/// `bounds` is the region the card may center within -- a caller with nothing worth
/// preserving underneath (Help, project-scope) passes the full frame; the palette passes
/// a shorter band so its own query row (painted separately, on the status row) stays
/// clear. Compact tier drops the blank padding row/column around the content but always
/// keeps the border and footer; the card otherwise sizes itself to `content_rows`,
/// clamped to what `bounds` can hold.
///
/// Hits are pushed in this order -- later pushes win under `hit_at`'s reverse search --
/// so a caller's own body hits (and `push_copyable` calls) painted after this returns
/// correctly shadow the blanket chrome below for their own rects:
/// 1. A full-frame `dismiss` hit (when given), so a click anywhere on the board behind
///    the card resolves to it unless something more specific shadows it.
/// 2. A blanket `ModalChrome` hit over the whole card, so every cell defaults to inert.
/// 3. `ModalClose` on the `[x]` control.
///
/// Per-call content for [`paint_modal_card`]: everything that varies between Help /
/// Palette / project-scope beyond the shared `frame` / `geo` / `bounds` / `hits` plumbing.
struct ModalCardSpec<'a> {
    title: &'a str,
    content_rows: u16,
    /// Let searchable options use spare outer margins before clipping their names.
    min_content_width: u16,
    legend: &'a [VerbEntry<'a>],
    /// A full-frame dismiss hit to push first, before the card's own chrome (see below).
    dismiss: Option<QueueHitTarget>,
    /// Per-entry hit targets for the footer legend, for cards whose choices live there
    /// (the launch card, AC-22). `None` leaves the legend inert, as every other card.
    legend_hits: Option<fn(usize) -> QueueHitTarget>,
}

/// Fixed row overhead a [`paint_modal_card`] with a footer legend (or not) spends on its
/// own chrome -- border top+bottom, the footer's rule+legend rows when it has one, and
/// blank vertical padding outside `Tier::Compact`. Callers that need to know how many
/// body rows will actually be visible *before* the card paints (e.g. to decide whether a
/// title needs a `▼` scroll marker) go through this, so that decision can never drift
/// from what the card itself later carves out of `bounds`.
fn modal_chrome_rows(tier: Tier, has_footer: bool) -> u16 {
    let pad: u16 = if tier == Tier::Compact { 0 } else { 1 };
    let footer_rows: u16 = if has_footer { 2 } else { 0 };
    2 + footer_rows + 2 * pad
}

fn modal_card_width(geo: &TierGeometry, bounds: Rect, min_content_width: u16) -> u16 {
    let pad: u16 = if geo.tier == Tier::Compact { 0 } else { 1 };
    bounds
        .width
        .saturating_sub(4)
        .clamp(1, 62)
        .max(min_content_width.saturating_add(2 + 2 * pad))
        .min(bounds.width)
}

/// Returns the content `Rect` the caller paints its body into (zero-area when nothing
/// fits, e.g. a zero-sized frame).
fn paint_modal_card(
    frame: &mut Frame<'_>,
    geo: &TierGeometry,
    surface: Rect,
    bounds: Rect,
    spec: ModalCardSpec<'_>,
    hits: &mut QueueHitMap,
) -> Rect {
    let ModalCardSpec {
        title,
        content_rows,
        min_content_width,
        legend,
        dismiss,
        legend_hits,
    } = spec;
    if geo.row_width == 0 || geo.height == 0 || bounds.width == 0 || bounds.height == 0 {
        return Rect::default();
    }
    if let Some(target) = dismiss {
        hits.push(target, Rect::new(0, 0, geo.row_width, geo.height));
    }

    // Blank inset around the content, shed on both axes in compact so its scarce cells
    // go to actual body text instead of decorative breathing room.
    let pad: u16 = if geo.tier == Tier::Compact { 0 } else { 1 };
    let card_w = modal_card_width(geo, bounds, min_content_width);
    let chrome_rows = modal_chrome_rows(geo.tier, !legend.is_empty());
    let shown_content = content_rows.min(bounds.height.saturating_sub(chrome_rows));
    let card_h = (chrome_rows + shown_content).min(bounds.height).max(1);
    let x0 = bounds.x + bounds.width.saturating_sub(card_w) / 2;
    let y0 = bounds.y + bounds.height.saturating_sub(card_h) / 2;
    let area = Rect::new(x0, y0, card_w, card_h);

    clear_area(frame.buffer_mut(), local_rect(surface, area));
    hits.push(QueueHitTarget::ModalChrome, area);

    let (top_line, close_x) = modal_title_border_row(title, card_w);
    paint_row_in(frame, surface, area, 0, top_line);
    if close_x < card_w {
        let close_w = 3.min(card_w.saturating_sub(close_x));
        hits.push(
            QueueHitTarget::ModalClose,
            Rect::new(x0 + close_x, y0, close_w, 1),
        );
    }

    let bottom_offset = card_h.saturating_sub(1);
    if bottom_offset > 0 {
        paint_row_in(
            frame,
            surface,
            area,
            bottom_offset,
            modal_plain_border_row('└', '─', '┘', card_w),
        );
    }
    let rule_offset = if !legend.is_empty() {
        Some(bottom_offset.saturating_sub(2))
    } else {
        None
    };
    if let Some(rule_offset) = rule_offset {
        let legend_offset = bottom_offset.saturating_sub(1);
        paint_row_in(
            frame,
            surface,
            area,
            rule_offset,
            modal_plain_border_row('├', '─', '┤', card_w),
        );
        let (legend_line, entry_hits) = modal_legend_line(legend, card_w as usize);
        paint_row_in(frame, surface, area, legend_offset, legend_line);
        if let Some(target_for) = legend_hits {
            let legend_y = y0.saturating_add(legend_offset);
            for (index, x, width) in entry_hits {
                hits.push(
                    target_for(index),
                    Rect::new(x0.saturating_add(x), legend_y, width.max(1), 1),
                );
            }
        }
    }

    // Side borders for every middle row that is not already a full `├─┤` / top / bottom
    // rule. Content, padding, and the legend line only had corners before — the box
    // looked open on the left and right.
    for row_offset in 1..bottom_offset {
        if rule_offset == Some(row_offset) {
            continue;
        }
        paint_modal_side_borders(frame, surface, area, row_offset);
    }

    Rect::new(
        x0.saturating_add(1 + pad),
        y0.saturating_add(1 + pad),
        card_w.saturating_sub(2 + 2 * pad),
        shown_content,
    )
}

/// Dim `│` on the left and right edges of one card row (content / padding / legend).
fn paint_modal_side_borders(frame: &mut Frame<'_>, surface: Rect, area: Rect, row_offset: u16) {
    if row_offset >= area.height || area.width == 0 {
        return;
    }
    let area = local_rect(surface, area);
    let y = area.y.saturating_add(row_offset);
    let style = style_dim();
    let buffer = frame.buffer_mut();
    buffer[(area.x, y)].set_symbol("│").set_style(style);
    if area.width > 1 {
        let right = area.x.saturating_add(area.width.saturating_sub(1));
        buffer[(right, y)].set_symbol("│").set_style(style);
    }
}

/// One row of a modal card's border/legend, painted at `area`'s `row_offset`-th row
/// (never past `area`'s own height).
fn paint_row_in(
    frame: &mut Frame<'_>,
    surface: Rect,
    area: Rect,
    row_offset: u16,
    line: Line<'static>,
) {
    if row_offset >= area.height {
        return;
    }
    let rect = Rect::new(area.x, area.y.saturating_add(row_offset), area.width, 1);
    put_line_at(frame, surface, rect, &line);
}

/// A plain dim border row: one corner glyph, a fill of `card_w - 2` cells, the other
/// corner glyph (`┌─…─┐` / `├─…─┤` / `└─…─┘`).
fn modal_plain_border_row(left: char, fill: char, right: char, card_w: u16) -> Line<'static> {
    let width = card_w as usize;
    let inner = width.saturating_sub(2);
    let mut text = String::with_capacity(width.max(1));
    text.push(left);
    text.extend(std::iter::repeat_n(fill, inner));
    text.push(right);
    bound_line(Line::from(Span::styled(text, style_dim())), width)
}

/// The card's top border, with its title and `[x]` close control integrated
/// (`┌─ Title ──…── [x]─┐`). Returns the painted line plus the close control's column
/// offset from the card's own left edge, so the caller can push a hit region that can
/// never drift from what was actually painted.
fn modal_title_border_row(title: &str, card_w: u16) -> (Line<'static>, u16) {
    let width = card_w as usize;
    let inner = width.saturating_sub(2);
    // Fixed furniture around the title and close control: "─ " + " " + " " + "[x]" + "─".
    const FIXED: usize = 8;
    let title_budget = inner.saturating_sub(FIXED + 1);
    let shown_title = present_line(title, title_budget);
    let title_w = display_width(&shown_title);
    let fill = inner.saturating_sub(FIXED + title_w).max(1);
    let close_x = (1 + 2 + title_w + 1 + fill + 1) as u16;

    // A titleless card (the launch card) keeps the rule continuous: the two pad cells around
    // the empty title become rule cells so the top border has no gap.
    let (lead, pad) = if shown_title.is_empty() {
        ("──".to_string(), "─".to_string())
    } else {
        ("─ ".to_string(), " ".to_string())
    };
    let spans = vec![
        Span::styled("┌".to_string(), style_dim()),
        Span::styled(lead, style_dim()),
        Span::styled(shown_title, style_bold()),
        Span::styled(pad, style_dim()),
        Span::styled("─".repeat(fill), style_dim()),
        Span::styled(" ".to_string(), style_dim()),
        Span::styled("[x]".to_string(), style_bold()),
        Span::styled("─".to_string(), style_dim()),
        Span::styled("┐".to_string(), style_dim()),
    ];
    (bound_line(Line::from(spans), width), close_x)
}

/// A modal card's footer legend line across the card's `card_w` cells: dim separators and
/// labels, bold keys, e.g. `  esc close · enter run`. The first and last cells belong to the
/// side borders, and one blank cell keeps the last entry off the right border. Hits are
/// (entry index, x from the card's left edge, width).
fn modal_legend_line(
    entries: &[VerbEntry<'_>],
    card_w: usize,
) -> (Line<'static>, Vec<(usize, u16, u16)>) {
    let keys: Vec<String> = entries.iter().map(|entry| entry.key.to_string()).collect();
    let fit = fit_verbs(entries, &keys, usize::MAX, card_w.saturating_sub(3), 1);
    let (line, hits) = paint_fitted_verbs(entries, &keys, &fit, 1, style_dim());
    let mut spans = vec![Span::styled(" ".to_string(), style_plain())];
    spans.extend(line.spans);
    let hits = hits
        .into_iter()
        .map(|(index, x, w)| (index, x.saturating_add(1), w))
        .collect();
    (Line::from(spans), hits)
}

/// The vertical band a modal card ( [`paint_modal_card`] ) may center within: the whole
/// row width, but never the rule/status/verb rows underneath -- the palette keeps its
/// query on the status row exactly as before, and the (now-blank) verb row stays intact
/// for every card so the board's own bottom chrome never gets painted over.
fn modal_bounds(geo: &TierGeometry) -> Rect {
    Rect::new(0, 0, geo.row_width, geo.rule_row.unwrap_or(geo.height))
}

/// Legend footer for the Help card.
const HELP_FOOTER: &[VerbEntry<'static>] = &[
    VerbEntry {
        key: "type",
        label: "search",
        shed: 1,
    },
    VerbEntry {
        key: "↑↓",
        label: "scroll",
        shed: 1,
    },
    VerbEntry {
        key: "esc",
        label: "clear / close",
        shed: 0,
    },
];

/// Legend footer for the command palette card.
const PALETTE_FOOTER: &[VerbEntry<'static>] = &[
    VerbEntry {
        key: "↑↓",
        label: "move",
        shed: 1,
    },
    VerbEntry {
        key: "enter",
        label: "run",
        shed: 0,
    },
    VerbEntry {
        key: "esc",
        label: "close",
        shed: 0,
    },
];

/// Legend footer for the project-scope card, with `s` naming the current order (`sort`).
/// A narrow card sheds `↑↓ move`, then the sort, then `enter choose`, keeping the seat that
/// is not guessable (`ctrl+f archive`) beside the way out.
/// AC-40: the picker's archived tab has its own verbs. `ctrl+f` still unarchives, it is
/// simply not advertised beside the chord that reads as the undo of filing.
fn project_picker_footer(archived_tab: bool, sort: &str) -> Vec<VerbEntry<'_>> {
    let sort = VerbEntry {
        key: "s",
        label: sort,
        shed: 2,
    };
    let esc = VerbEntry {
        key: "esc",
        label: "close",
        shed: 0,
    };
    // `ctrl+e` edits the highlighted project's title in place, on either tab.
    let title = VerbEntry {
        key: "ctrl+e",
        label: "title",
        shed: 2,
    };
    if archived_tab {
        return vec![
            VerbEntry {
                key: "ctrl+u",
                label: "unarchive",
                shed: 0,
            },
            VerbEntry {
                key: "enter",
                label: "open",
                shed: 1,
            },
            sort,
            title,
            esc,
        ];
    }
    vec![
        VerbEntry {
            key: "↑↓",
            label: "move",
            shed: 3,
        },
        VerbEntry {
            key: "enter",
            label: "choose",
            shed: 1,
        },
        sort,
        VerbEntry {
            key: "ctrl+f",
            label: "archive",
            shed: 0,
        },
        title,
        esc,
    ]
}

/// Every tabbed filter / view picker's legend: `tab` (or `←` / `→`) switches tabs. A narrow
/// card keeps that seat, which is not guessable, beside the way out.
const FILTER_PICKER_FOOTER: &[VerbEntry<'static>] = &[
    VerbEntry {
        key: "tab",
        label: "switch",
        shed: 0,
    },
    VerbEntry {
        key: "↑↓",
        label: "move",
        shed: 2,
    },
    VerbEntry {
        key: "enter",
        label: "choose",
        shed: 1,
    },
    VerbEntry {
        key: "esc",
        label: "close",
        shed: 0,
    },
];

const SCOPE_FOOTER: &[VerbEntry<'static>] = &[
    VerbEntry {
        key: "↑↓",
        label: "move",
        shed: 1,
    },
    VerbEntry {
        key: "enter",
        label: "choose",
        shed: 0,
    },
    VerbEntry {
        key: "esc",
        label: "close",
        shed: 0,
    },
];

/// The assignee picker on a person row: `ctrl+x remove` joins the legend. A narrow card sheds
/// `↑↓ move`, then `enter choose`, before the removal key nobody would guess.
const ASSIGNEE_PERSON_FOOTER: &[VerbEntry<'static>] = &[
    VerbEntry {
        key: "↑↓",
        label: "move",
        shed: 2,
    },
    VerbEntry {
        key: "enter",
        label: "choose",
        shed: 1,
    },
    VerbEntry {
        key: "ctrl+x",
        label: "remove",
        shed: 0,
    },
    VerbEntry {
        key: "esc",
        label: "close",
        shed: 0,
    },
];

/// Append a scroll marker to a card title when its body is windowed (`▲`/`▼`/both).
fn titled_with_scroll_marker(title: &str, above: bool, below: bool) -> String {
    if !above && !below {
        return title.to_string();
    }
    let mut owned = format!("{title} ");
    if above {
        owned.push('▲');
    }
    if below {
        owned.push('▼');
    }
    owned
}

fn paint_palette_overlay(
    frame: &mut Frame<'_>,
    geo: &TierGeometry,
    surface: Rect,
    query: &str,
    commands: &[PaletteCommandRow],
    hits: &mut QueueHitMap,
) {
    let width = geo.row_width;
    let height = geo.height;
    if width == 0 || height < 3 {
        return;
    }
    let bounds = modal_bounds(geo);
    // Derived from the same chrome math `paint_modal_card` itself uses, rather than a
    // separate guess (`viewport_height` belongs to the board list, not this card) -- a
    // mismatch here would either scroll past what the card can paint (leaving the
    // "selected" row visually missing) or paint into the card's own footer.
    let capacity = bounds
        .height
        .saturating_sub(modal_chrome_rows(geo.tier, true));
    let max_rows = if geo.tier == Tier::Compact {
        capacity.max(1) as usize
    } else {
        6usize.min(capacity.max(1) as usize)
    };
    let rows = max_rows.min(commands.len());
    let selected = commands
        .iter()
        .position(|command| command.selected)
        .unwrap_or(0);
    let scroll = if rows == 0 || selected < rows {
        0
    } else {
        (selected + 1 - rows).min(commands.len() - rows)
    };
    let above = scroll > 0;
    let below = rows > 0 && scroll + rows < commands.len();
    let title = titled_with_scroll_marker("command", above, below);

    let content = paint_modal_card(
        frame,
        geo,
        surface,
        bounds,
        ModalCardSpec {
            title: &title,
            content_rows: rows as u16,
            min_content_width: 0,
            legend: PALETTE_FOOTER,
            dismiss: None,
            legend_hits: None,
        },
        hits,
    );
    if content.width > 0 && content.height > 0 {
        let paintable = rows.min(content.height as usize);
        for (j, cmd) in commands.iter().skip(scroll).take(paintable).enumerate() {
            let y = content.y.saturating_add(j as u16);
            let pre = if cmd.selected { "▸ " } else { "  " };
            let text = format!("{pre}{}", cmd.label);
            let style = if cmd.selected {
                style_reverse()
            } else {
                style_plain()
            };
            let rect = Rect::new(content.x, y, content.width, 1);
            put_line_at(
                frame,
                surface,
                rect,
                &paint_bounded_line(&text, content.width, style),
            );
            // Index into the full (unscrolled) command list, so a click resolves to the
            // same command `BoardModel::visible_commands()` would name at that position
            // regardless of which window is currently painted.
            hits.push(QueueHitTarget::Command(scroll + j), rect);
            hits.push_copyable(rect);
        }
    }

    // Query sits on the status row when present; otherwise the last content row -- the
    // card's own bounds stop above this row, so caret placement here stays exactly as
    // simple as before the card existed. A footer-less wide column leaves the query to the
    // shared footer.
    if !geo.owns_footer() {
        return;
    }
    let query_row = geo.status_row.unwrap_or(height.saturating_sub(2));
    paint_palette_query(frame, surface, query_row, width, query, hits);
}

fn paint_palette_query(
    frame: &mut Frame<'_>,
    surface: Rect,
    query_row: u16,
    width: u16,
    query: &str,
    hits: &mut QueueHitMap,
) {
    let q = format!(" :{query}");
    put_line(
        frame,
        surface,
        query_row,
        width,
        &paint_bounded_line(&q, width, style_bold()),
    );
    // the query row is chrome too -- typing to filter is the only
    // route it offers, so a click on it is inert rather than a dismissal.
    hits.push(
        QueueHitTarget::CommandChrome,
        Rect::new(0, query_row, width, 1),
    );
}

fn wrap_help_lines(lines: &[String], width: u16) -> Vec<String> {
    let mut wrapped = Vec::new();
    for line in lines {
        let trimmed = line.trim();
        let heading = !trimmed.is_empty() && trimmed == trimmed.to_ascii_uppercase();
        if trimmed.is_empty() || heading {
            wrapped.push(line.clone());
            continue;
        }

        let body = line.strip_prefix(' ').unwrap_or(line);
        let Some(separator) = body.find("  ") else {
            wrapped.push(line.clone());
            continue;
        };
        let chord = &body[..separator];
        let action = body[separator..].trim_start();
        let prefix = format!(" {chord:<17}  ");
        let indent = display_width(&prefix);
        let action_width = (width as usize).saturating_sub(indent).max(1);
        let segments = crate::ui::edit::wrap_text_lines(action, action_width);
        for (index, segment) in segments.into_iter().enumerate() {
            if index == 0 {
                wrapped.push(format!("{prefix}{}", segment));
            } else {
                wrapped.push(format!("{}{}", " ".repeat(indent), segment));
            }
        }
    }
    wrapped
}

fn paint_help_overlay(
    frame: &mut Frame<'_>,
    geo: &TierGeometry,
    surface: Rect,
    query: &str,
    lines: &[String],
    scroll: usize,
    hits: &mut QueueHitMap,
) {
    if geo.row_width == 0 || geo.height == 0 || lines.is_empty() {
        return;
    }
    // Compact drops decorative group spacing and the redundant leading body indent.
    let shown: Vec<String> = if geo.tier == Tier::Compact {
        lines
            .iter()
            .filter(|line| !line.is_empty())
            .map(|line| line.trim_start().to_string())
            .collect()
    } else {
        lines.to_vec()
    };

    // The shared card still centers in the whole frame. Half the frame is the normal hard
    // ceiling; below 15 rows, allow the sixth row needed for border, search, divider, group,
    // and one binding.
    let bounds = Rect::new(0, 0, geo.row_width, geo.height);
    let pad: u16 = if geo.tier == Tier::Compact { 0 } else { 1 };
    let content_width = modal_card_width(geo, bounds, 0).saturating_sub(2 + 2 * pad);
    let shown = wrap_help_lines(&shown, content_width);
    let max_card_height = if geo.height < 15 {
        (geo.height / 2).max(6).min(geo.height)
    } else {
        (geo.height / 2).max(1)
    };
    let legend = if geo.tier == Tier::Compact {
        &[]
    } else {
        HELP_FOOTER
    };
    let content_capacity =
        max_card_height.saturating_sub(modal_chrome_rows(geo.tier, !legend.is_empty())) as usize;
    let list_capacity = content_capacity.saturating_sub(2); // focused search row + divider
    let max_scroll = shown.len().saturating_sub(list_capacity);
    hits.help_max_scroll = Some(max_scroll);
    let scroll = scroll.min(max_scroll);
    let window: Vec<String> = shown
        .iter()
        .skip(scroll)
        .take(list_capacity)
        .cloned()
        .collect();
    let title = titled_with_scroll_marker("help", scroll > 0, scroll + window.len() < shown.len());
    let content = paint_modal_card(
        frame,
        geo,
        surface,
        bounds,
        ModalCardSpec {
            title: &title,
            content_rows: (2 + window.len()) as u16,
            min_content_width: 0,
            legend,
            dismiss: Some(QueueHitTarget::HelpDismiss),
            legend_hits: None,
        },
        hits,
    );
    if content.height == 0 {
        return;
    }

    let prefix = " / ";
    let query_width = content.width.saturating_sub(display_width(prefix) as u16) as usize;
    let draft = EditBuffer::new(query, query.chars().count());
    let (query_text, cursor_col) = escaped_line_window(&draft, query_width);
    let search_line = if query.is_empty() {
        Line::from(vec![
            Span::styled(prefix.to_string(), style_bold()),
            Span::styled("search keys or actions…".to_string(), style_dim()),
        ])
    } else {
        Line::from(vec![
            Span::styled(prefix.to_string(), style_bold()),
            Span::styled(query_text, style_plain()),
        ])
    };
    let search_rect = Rect::new(content.x, content.y, content.width, 1);
    put_line_at(
        frame,
        surface,
        search_rect,
        &bound_line(search_line, content.width as usize),
    );
    place_edit_cursor(
        frame,
        local_rect(surface, search_rect),
        (display_width(prefix) as u16).saturating_add(cursor_col),
    );

    if content.height > 1 {
        let divider_rect = Rect::new(content.x, content.y.saturating_add(1), content.width, 1);
        put_line_at(frame, surface, divider_rect, &paint_rule_row(content.width));
    }

    for (j, ln) in window
        .iter()
        .take(content.height.saturating_sub(2) as usize)
        .enumerate()
    {
        let y = content.y.saturating_add(2 + j as u16);
        let rect = Rect::new(content.x, y, content.width, 1);
        let heading = !ln.trim().is_empty() && ln.trim() == ln.trim().to_ascii_uppercase();
        put_line_at(
            frame,
            surface,
            rect,
            &paint_bounded_line(
                ln,
                content.width,
                if heading { style_bold() } else { style_plain() },
            ),
        );
        hits.push_copyable(rect);
    }
}

/// The task page's fixed frame: header, divider, and meta footer surround one
/// scrollable content viewport. Notes and steps flow through that viewport together.
pub struct TaskPageLayout {
    /// First row the page must not paint (the lowest chrome row, or the frame height).
    pub bottom: u16,
    pub title_y: u16,
    pub divider_y: Option<u16>,
    pub notes_y: u16,
    pub notes_rows: u16,
    pub meta_y: Option<u16>,
}

/// A shared page-content flow: steps follow the notes with two blank rows between
/// them, and the whole resulting stream scrolls.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct PageContentLayout {
    pub steps_start: usize,
    /// First row of the PAPER TRAIL, one blank row after `+ step`.
    pub trail_start: usize,
    pub total_rows: usize,
    pub max_scroll: usize,
}

pub fn page_content_layout(
    note_rows: usize,
    steps: usize,
    trail_rows: usize,
    viewport_rows: u16,
) -> PageContentLayout {
    let note_rows = note_rows.max(1);
    let viewport = viewport_rows as usize;
    // Two blank rows after notes keep the steps visually separated from the note,
    // regardless of viewport size. A trailing blank similarly separates the final
    // content section from the fixed footer when it scrolls into view.
    let steps_start = if steps == 0 {
        note_rows
    } else {
        note_rows.saturating_add(2)
    };
    let trail_start = steps_start + usize::from(steps > 0) + steps + 1;
    let total_rows = if trail_rows == 0 {
        trail_start
    } else {
        trail_start + trail_rows + 1
    };
    PageContentLayout {
        steps_start,
        trail_start,
        total_rows,
        max_scroll: total_rows.saturating_sub(viewport),
    }
}

/// The fixed frame around the task page's shared content viewport, which owns the
/// notes/steps allocation and scrolls as one region. The footer uses the same wrap engine
/// and width as its painter.
pub fn task_page_layout_with_meta(
    geo: &TierGeometry,
    title_rows: u16,
    meta: &str,
) -> TaskPageLayout {
    task_page_layout_rows(geo, title_rows, footer_rows(meta, geo.row_width).len())
}

fn footer_rows(meta: &str, width: u16) -> Vec<super::edit::WrappedRow> {
    super::edit::wrap_text(meta, usize::from(width.saturating_sub(2)))
}

fn task_page_layout_rows(
    geo: &TierGeometry,
    title_rows: u16,
    footer_rows: usize,
) -> TaskPageLayout {
    let bottom = [geo.rule_row, geo.status_row, geo.verb_row]
        .into_iter()
        .flatten()
        .min()
        .unwrap_or(geo.height);
    // Blank row 0, the title's wrapped rows from 1, divider, notes, steps, meta last.
    let title_rows = title_rows.max(1);
    let title_y: u16 = if bottom >= 2 { 1 } else { 0 };
    let title_end = title_y.saturating_add(title_rows);
    // Even at tiny heights the footer cannot overlap the title or the last note row.
    let footer_rows = u16::try_from(footer_rows)
        .unwrap_or(u16::MAX)
        .min(bottom.saturating_sub(title_end.saturating_add(1)));
    let meta_y = (bottom >= 4 && footer_rows > 0).then(|| bottom - footer_rows);
    let content_end = meta_y.unwrap_or(bottom);
    // The divider shows only when a note row survives under it; otherwise the
    // notes body starts directly under the title.
    let divider_y = if content_end >= title_end.saturating_add(2) {
        Some(title_end)
    } else {
        None
    };
    let notes_y = if bottom > title_end {
        divider_y.map(|y| y + 1).unwrap_or(title_end)
    } else {
        bottom
    };
    let content_rows = content_end.saturating_sub(notes_y);
    TaskPageLayout {
        bottom,
        title_y,
        divider_y,
        notes_y,
        notes_rows: content_rows,
        meta_y,
    }
}

/// Layout for the task page painted as a wide column: the header rule owns the selector row,
/// the body starts on the row after it, and the meta footer keeps the last row above the
/// shared footer. There is no in-page title block and no divider.
pub fn task_column_layout(geo: &TierGeometry) -> TaskPageLayout {
    task_column_layout_rows(geo, 1)
}

pub fn task_column_layout_with_meta(geo: &TierGeometry, meta: &str) -> TaskPageLayout {
    task_column_layout_rows(geo, footer_rows(meta, geo.row_width).len())
}

fn task_column_layout_rows(geo: &TierGeometry, footer_rows: usize) -> TaskPageLayout {
    let bottom = [geo.rule_row, geo.status_row, geo.verb_row]
        .into_iter()
        .flatten()
        .min()
        .unwrap_or(geo.height);
    let title_y = geo.selector_row.unwrap_or(0).min(bottom.saturating_sub(1));
    // The header is two rows: the title (glyph, identifier, state slot) on the selector
    // row and its dash rule directly under it. The body starts on the row below the rule.
    let notes_y = title_y.saturating_add(2).min(bottom);
    let footer_rows = u16::try_from(footer_rows)
        .unwrap_or(u16::MAX)
        .min(bottom.saturating_sub(notes_y.saturating_add(1)));
    let meta_y = (footer_rows > 0).then(|| bottom - footer_rows);
    let content_end = meta_y.unwrap_or(bottom);
    TaskPageLayout {
        bottom,
        title_y,
        divider_y: None,
        notes_y,
        notes_rows: content_end.saturating_sub(notes_y),
        meta_y,
    }
}

/// The task page: full-height takeover hiding the selector row, header + notes + meta
/// footer. Field clicks reuse the shared-form hit targets, so one mouse map serves the
/// page and the form alike. `column` paints the wide-column body only: the header rule on
/// the selector row belongs to [`draw_task_column`].
#[allow(clippy::too_many_arguments)]
fn paint_task_page(
    frame: &mut Frame<'_>,
    geo: &TierGeometry,
    surface: Rect,
    header_rows: &[String],
    header_identifier: Option<&str>,
    header_identifier_task: Option<Uuid>,
    title_cursor: Option<(u16, u16)>,
    status_word: &str,
    notes_rows: &[String],
    notes_cursor: Option<(u16, u16)>,
    more_lines: usize,
    step_views: &[StepView],
    stored_step_count: usize,
    step_cursor: Option<usize>,
    step_add_selected: bool,
    step_scroll: usize,
    step_marked: Option<usize>,
    inline_step_editor: Option<&InlineStepEditor<'_>>,
    block_rows: &[BlockPageRow],
    block_cursor: Option<(usize, u16)>,
    trail_rows: &[BlockPageRow],
    meta: &str,
    meta_assignee_x: Option<u16>,
    meta_assignee_width: u16,
    meta_base_x: Option<u16>,
    meta_base_width: u16,
    meta_scope_x: u16,
    meta_scope_width: u16,
    thread_slot_width: Option<u16>,
    focus: Option<CaptureField>,
    footer_input_open: bool,
    column: bool,
    hits: &mut QueueHitMap,
) -> Option<TaskPageLayout> {
    let width = geo.row_width;
    if width == 0 || geo.height == 0 {
        return None;
    }
    let title_row_count = header_rows.len().max(1) as u16;
    let lay = if column {
        task_column_layout_with_meta(geo, meta)
    } else {
        task_page_layout_with_meta(geo, title_row_count, meta)
    };
    if lay.bottom == 0 {
        return None;
    }
    if !column {
        clear_area(
            frame.buffer_mut(),
            local_rect(surface, Rect::new(0, 0, width, lay.bottom)),
        );
    }

    // Header: every wrapped title row paints bold under a shared left gutter;
    // row 0 carries the status glyph and frames the dim right-aligned status
    // word, later rows indent into the glyph column. The scrollbar belongs only
    // to the content viewport below.
    let header_width = width.saturating_sub(2);
    let word = display_width(status_word);
    // The broad title region sits beneath the identifier hit so a view-mode header can
    // reserve the prefix for copy without making the rest of the title interactive.
    if !column {
        hits.push(
            QueueHitTarget::FormTitle,
            Rect::new(0, lay.title_y, width, title_row_count),
        );
    }
    if !column {
        for (offset, row_text) in header_rows.iter().enumerate() {
            let y = lay.title_y.saturating_add(offset as u16);
            // The builder caps `header_rows` to the page body; this clamp holds even
            // if a future caller forgets, because painting past `bottom` would
            // overwrite the rule/status/verb chrome the page must keep.
            if y >= lay.bottom {
                break;
            }
            let line = if offset == 0 {
                let (glyph, title) = row_text.split_once(' ').unwrap_or((row_text, ""));
                let prefix = format!("  {glyph} ");
                let identifier = header_identifier.unwrap_or_default();
                let identifier_gap = if identifier.is_empty() { "" } else { " " };
                let used = display_width(&prefix)
                    .saturating_add(display_width(identifier))
                    .saturating_add(display_width(identifier_gap))
                    .saturating_add(display_width(title));
                let mut spans = vec![Span::styled(prefix, style_bold())];
                if !identifier.is_empty() {
                    spans.push(Span::styled(identifier.to_string(), style_dim()));
                    spans.push(Span::styled(identifier_gap.to_string(), style_bold()));
                    if let Some(task) = header_identifier_task {
                        hits.push(
                            QueueHitTarget::TaskNumber(task),
                            Rect::new(
                                4,
                                y,
                                u16::try_from(display_width(identifier)).unwrap_or(u16::MAX),
                                1,
                            ),
                        );
                    }
                }
                spans.push(Span::styled(title.to_string(), style_bold()));
                if used + word < header_width as usize {
                    spans.push(Span::raw(" ".repeat(header_width as usize - used - word)));
                    spans.push(Span::styled(status_word.to_string(), style_dim()));
                }
                let title_cells = used.saturating_sub(4);
                if title_cells > 0 {
                    hits.push_copyable(Rect::new(
                        4,
                        y,
                        u16::try_from(title_cells).unwrap_or(u16::MAX),
                        1,
                    ));
                }
                Line::from(spans)
            } else {
                let has_identifier =
                    header_identifier.is_some_and(|identifier| !identifier.is_empty());
                let title_indent = 4usize
                    .saturating_add(header_identifier.map(display_width).unwrap_or(0))
                    .saturating_add(usize::from(has_identifier));
                let painted = format!("{}{row_text}", " ".repeat(title_indent));
                let title_cells = display_width(&painted).saturating_sub(title_indent);
                if title_cells > 0 {
                    hits.push_copyable(Rect::new(
                        u16::try_from(title_indent).unwrap_or(u16::MAX),
                        y,
                        u16::try_from(title_cells).unwrap_or(u16::MAX),
                        1,
                    ));
                }
                Line::from(Span::styled(painted, style_bold()))
            };
            put_line(frame, surface, y, header_width, &line);
        }
    }
    if !column {
        if let Some((cursor_row, cursor_col)) = title_cursor {
            // Every title row shares the four-cell gutter (two leading blanks plus
            // glyph and space), so the wrapped field starts at column 4 on all of them.
            let field_x = 4u16.min(width.saturating_sub(1));
            place_edit_cursor_at(
                frame,
                local_rect(
                    surface,
                    Rect::new(
                        field_x,
                        lay.title_y,
                        width.saturating_sub(field_x),
                        title_row_count,
                    ),
                ),
                cursor_row.min(title_row_count.saturating_sub(1)),
                cursor_col.min(width.saturating_sub(field_x).saturating_sub(1)),
            );
        }
    }

    // Divider, its right end naming wrapped note rows the window does not show.
    if let Some(y) = lay.divider_y {
        let tail = if more_lines > 0 {
            format!(" {more_lines} more ↓ ")
        } else {
            String::new()
        };
        let tail_w = display_width(&tail);
        let divider_width = width.saturating_sub(2);
        let dash_count = (divider_width as usize)
            .saturating_sub(2)
            .saturating_sub(tail_w);
        let dashes = "─".repeat(dash_count);
        put_line(
            frame,
            surface,
            y,
            divider_width,
            &Line::from(vec![
                Span::styled(format!("  {dashes}"), style_dim()),
                Span::styled(tail, style_dim()),
            ]),
        );
    }

    // Notes and steps form one vertical stream. Steps begin two blank rows after the
    // notes, and the header and metadata footer never participate in this scroll.
    // A blocked task's BLOCKED section and its rule lead the stream, ahead of the notes.
    let block_count = block_rows.len();
    let note_count = notes_rows.len().max(1);
    let step_rows: usize = step_views.iter().map(|step| step.rows.len().max(1)).sum();
    // Every checklist has a trailing add control, including an empty one.
    let content = page_content_layout(
        block_count + note_count,
        step_rows + 1,
        trail_rows.len(),
        lay.notes_rows,
    );
    let scroll = step_scroll.min(content.max_scroll);
    // Content has a two-cell gutter on both sides. An overflowing page keeps its
    // scrollbar outside that right gutter at the frame edge.
    let content_width = width.saturating_sub(if content.max_scroll > 0 { 3 } else { 2 });
    let notes_style = if focus == Some(CaptureField::Notes) {
        style_bold()
    } else {
        style_plain()
    };
    let done = step_views
        .iter()
        .filter(|step| !step.inserted)
        .take(stored_step_count)
        .filter(|step| step.done)
        .count();
    let inline_editor_first_row = inline_step_editor.map(|editor| {
        content.steps_start.saturating_add(1).saturating_add(
            step_views
                .iter()
                .take(editor.index)
                .map(|step| step.rows.len().max(1))
                .sum::<usize>(),
        )
    });
    // Whether a fenced code block is open before the next notes row, carried row to row so
    // only the first visible notes row counts the fences above it.
    let mut fence_carry: Option<(usize, bool)> = None;
    for visible in 0..lay.notes_rows as usize {
        let absolute = scroll + visible;
        if absolute >= content.total_rows {
            break;
        }
        let y = lay.notes_y.saturating_add(visible as u16);
        let section = if absolute >= content.trail_start {
            trail_rows.get(absolute - content.trail_start)
        } else if absolute < block_count {
            block_rows.get(absolute)
        } else {
            None
        };
        if absolute >= content.trail_start || absolute < block_count {
            let Some(row) = section else {
                continue;
            };
            put_line(
                frame,
                surface,
                y,
                content_width,
                &paint_section_row(row, content_width),
            );
            if let Some(target) = row.target {
                hits.push(target, Rect::new(0, y, content_width, 1));
            }
            if !matches!(row.kind, BlockRowKind::Rule) {
                hits.push_copyable(Rect::new(2, y, content_width.saturating_sub(3), 1));
            }
        } else if absolute < block_count + note_count {
            let absolute = absolute - block_count;
            let text = notes_rows
                .get(absolute)
                .map(String::as_str)
                .unwrap_or("no notes yet");
            let style = if notes_rows.is_empty() {
                style_dim()
            } else {
                notes_style
            };
            let painted = if notes_rows.is_empty() || focus == Some(CaptureField::Notes) {
                paint_bounded_line(&format!("  {text} "), content_width, style)
            } else {
                let before = match fence_carry {
                    // The reference paint counts every row's fences afresh.
                    Some((next, open)) if next == absolute && !full_list_build() => open,
                    _ => {
                        notes_rows
                            .iter()
                            .take(absolute)
                            .filter(|row| crate::ui::markdown::is_fence_line(row))
                            .count()
                            % 2
                            == 1
                    }
                };
                fence_carry = Some((
                    absolute + 1,
                    before != crate::ui::markdown::is_fence_line(text),
                ));
                let mut in_fence = before;
                crate::ui::markdown::paint_notes_line(
                    &format!("  {text} "),
                    content_width as usize,
                    style,
                    &mut in_fence,
                )
            };
            put_line(frame, surface, y, content_width, &painted);
            hits.push(
                QueueHitTarget::FormNotes(absolute),
                Rect::new(0, y, content_width, 1),
            );
            // Notes body past the two-cell gutter (and the trailing pad space).
            hits.push_copyable(Rect::new(2, y, content_width.saturating_sub(3), 1));
        } else if absolute == content.steps_start {
            put_line(
                frame,
                surface,
                y,
                content_width,
                &paint_bounded_line(
                    &format!("  steps {done}/{stored_step_count}"),
                    content_width,
                    style_dim(),
                ),
            );
        } else if absolute > content.steps_start {
            let mut row = absolute - content.steps_start - 1;
            let mut found = None;
            for (index, step) in step_views.iter().enumerate() {
                let rows = step.rows.len().max(1);
                if row < rows {
                    found = Some((index, step, row));
                    break;
                }
                row -= rows;
            }
            if let Some((index, step, row_in_step)) = found {
                // Cursor, mark, and hit indices address stored steps, so a positioned add
                // draft painted between them takes no index of its own.
                let stored = (!step.inserted).then(|| {
                    index
                        - step_views
                            .iter()
                            .take(index)
                            .filter(|step| step.inserted)
                            .count()
                });
                let first_row = row_in_step == 0;
                let gutter = if first_row && stored.is_some() && stored == step_cursor {
                    "▸ "
                } else {
                    "  "
                };
                let glyph = if stored.is_some() && stored == step_marked {
                    "✗"
                } else if step.done {
                    "✓"
                } else {
                    "▪"
                };
                let text = step
                    .rows
                    .get(row_in_step)
                    .map(String::as_str)
                    .unwrap_or_default();
                let prefix = if first_row {
                    format!("{gutter}{glyph} ")
                } else {
                    "    ".to_string()
                };
                let editing = inline_step_editor.is_some_and(|editor| editor.index == index);
                let shown_text = if editing && text.trim().is_empty() && first_row {
                    inline_step_editor
                        .and_then(|editor| editor.refusal)
                        .map(|refusal| format!("step… · {refusal}"))
                        .unwrap_or_else(|| "step…".to_string())
                } else {
                    text.to_string()
                };
                put_line(
                    frame,
                    surface,
                    y,
                    content_width,
                    &paint_bounded_line(
                        &format!("{prefix}{shown_text} "),
                        content_width,
                        if editing { style_bold() } else { style_plain() },
                    ),
                );
                if let Some(stored) = stored {
                    hits.push(
                        QueueHitTarget::Step(stored),
                        Rect::new(0, y, content_width, 1),
                    );
                }
                // Every wrapped row belongs to the same step. The continuation aligns with
                // the first row's text and remains copyable without its selection gutter.
                let step_prefix = 4u16;
                hits.push_copyable(Rect::new(
                    step_prefix,
                    y,
                    content_width.saturating_sub(step_prefix).saturating_sub(1),
                    1,
                ));
            } else if row == 0 {
                put_line(
                    frame,
                    surface,
                    y,
                    content_width,
                    &paint_bounded_line(
                        if step_add_selected {
                            "▸ + step"
                        } else {
                            "   + step"
                        },
                        content_width,
                        if step_add_selected {
                            style_plain()
                        } else {
                            style_dim()
                        },
                    ),
                );
                hits.push(QueueHitTarget::StepAdd, Rect::new(0, y, content_width, 1));
            }
        }
    }
    if let (Some(editor), Some(first_row)) = (inline_step_editor, inline_editor_first_row) {
        let cursor_row = first_row.saturating_add(editor.cursor_row as usize);
        if cursor_row >= scroll && cursor_row < scroll.saturating_add(lay.notes_rows as usize) {
            place_edit_cursor_at(
                frame,
                local_rect(
                    surface,
                    Rect::new(
                        4,
                        lay.notes_y,
                        content_width.saturating_sub(5),
                        lay.notes_rows,
                    ),
                ),
                u16::try_from(cursor_row.saturating_sub(scroll)).unwrap_or(u16::MAX),
                editor.cursor_col.min(content_width.saturating_sub(5)),
            );
        }
    }
    if let Some((row, col)) = block_cursor {
        if row >= scroll && row < scroll.saturating_add(lay.notes_rows as usize) {
            place_edit_cursor_at(
                frame,
                local_rect(
                    surface,
                    Rect::new(0, lay.notes_y, content_width, lay.notes_rows),
                ),
                u16::try_from(row - scroll).unwrap_or(u16::MAX),
                col.min(content_width.saturating_sub(1)),
            );
        }
    }
    if let Some((row, col)) = notes_cursor {
        place_edit_cursor_at(
            frame,
            local_rect(
                surface,
                Rect::new(
                    2,
                    lay.notes_y,
                    content_width.saturating_sub(3),
                    lay.notes_rows,
                ),
            ),
            row.saturating_sub(u16::try_from(scroll).unwrap_or(u16::MAX))
                .min(lay.notes_rows.saturating_sub(1)),
            col.min(content_width.saturating_sub(2)),
        );
    }
    if content.max_scroll > 0 {
        paint_page_scrollbar(
            frame,
            surface,
            hits,
            &lay,
            width,
            scroll,
            content.total_rows,
        );
    }

    // Every footer row shares the inset. Field offsets are unwrapped display-cell
    // ranges, intersected with each wrapped row for both selection and pointer hits.
    if let Some(y) = lay.meta_y {
        let rows = footer_rows(meta, width);
        for (offset, row) in rows.iter().take(usize::from(lay.bottom - y)).enumerate() {
            put_line(
                frame,
                surface,
                y + offset as u16,
                width,
                &Line::from(Span::styled(format!("  {}", row.text), style_dim())),
            );
        }

        let mut component_x = 0u16;
        let mut thread_slot = None;
        let mut after_slot = None;
        let mut due_slot = None;
        let mut before_slots: Vec<(u64, u16, u16)> = Vec::new();
        for component in meta.split(" · ") {
            if component_x >= meta_scope_x {
                break;
            }
            let component_width = u16::try_from(display_width(component)).unwrap_or(u16::MAX);
            if let Some(list) = component.strip_prefix("before ") {
                let mut x = component_x.saturating_add(7);
                for item in list.split(", ") {
                    let cells = u16::try_from(display_width(item)).unwrap_or(u16::MAX);
                    if let Some(number) = item.strip_prefix('T').and_then(|n| n.parse().ok()) {
                        before_slots.push((number, x, cells));
                    }
                    x = x.saturating_add(cells).saturating_add(2);
                }
            }
            if component == "thread" || component.starts_with('#') {
                thread_slot = Some((component_x, component_width));
            }
            if component == "after" || component.starts_with("after T") {
                after_slot = Some((component_x, component_width));
            }
            if component == "due" || component.starts_with("due ") {
                due_slot = Some((component_x, component_width));
            }
            component_x = component_x
                .saturating_add(component_width)
                .saturating_add(3);
        }
        // A meta line with no thread component (hand-built fixtures) uses the aggregate width.
        if thread_slot.is_none() {
            thread_slot = thread_slot_width.map(|slot_width| (0, slot_width));
        }
        let slots = [
            (
                CaptureField::Assignee,
                QueueHitTarget::FormAssignee,
                meta_assignee_x.map(|x| (x, meta_assignee_width)),
            ),
            (
                CaptureField::Base,
                QueueHitTarget::FormBase,
                meta_base_x.map(|x| (x, meta_base_width)),
            ),
            (CaptureField::Due, QueueHitTarget::FormDue, due_slot),
            (CaptureField::After, QueueHitTarget::FormAfter, after_slot),
            (
                CaptureField::Thread,
                QueueHitTarget::FormThread,
                thread_slot,
            ),
            (
                CaptureField::Scope,
                QueueHitTarget::FormScope,
                Some((meta_scope_x, meta_scope_width)),
            ),
        ];
        for (field, target, slot) in slots {
            let Some((start, cells)) = slot else { continue };
            for area in footer_field_rects(meta, &rows, &lay, start, cells, width) {
                if focus == Some(field) {
                    let buffer = frame.buffer_mut();
                    for x in area.x..area.right() {
                        buffer[(
                            surface.x.saturating_add(x),
                            surface.y.saturating_add(area.y),
                        )]
                            .set_style(
                                Style::default()
                                    .add_modifier(Modifier::REVERSED)
                                    .remove_modifier(Modifier::DIM),
                            );
                    }
                }
                if !footer_input_open {
                    hits.push(target, area);
                }
            }
        }
        if !footer_input_open {
            for (number, start, cells) in before_slots {
                for area in footer_field_rects(meta, &rows, &lay, start, cells, width) {
                    hits.push(QueueHitTarget::FooterBefore(number), area);
                }
            }
        }
    }
    Some(lay)
}

/// One row of a task-page section (BLOCKED, REVIEW, PAPER TRAIL): the `▸` gutter on a selected
/// stop, the closing rule, or text in the row's weight.
fn paint_section_row(row: &BlockPageRow, content_width: u16) -> Line<'static> {
    let gutter = if row.selected { "▸ " } else { "  " };
    let room = (content_width as usize).saturating_sub(2);
    match row.kind {
        BlockRowKind::Rule => paint_bounded_line(
            &format!("  {}", "─".repeat(room)),
            content_width,
            style_plain(),
        ),
        kind => paint_bounded_line(
            &format!("{gutter}{}", row.text),
            content_width,
            match kind {
                BlockRowKind::Dim => style_dim(),
                BlockRowKind::Bold => style_bold(),
                _ => style_plain(),
            },
        ),
    }
}

/// Project an unwrapped display-cell range through the shared wrap engine's rows.
/// Raw scalar offsets locate row starts, while display widths preserve wide glyphs.
fn footer_field_rects(
    meta: &str,
    rows: &[super::edit::WrappedRow],
    lay: &TaskPageLayout,
    start: u16,
    cells: u16,
    width: u16,
) -> Vec<Rect> {
    let Some(y) = lay.meta_y else {
        return Vec::new();
    };
    let mut offsets = vec![0usize];
    for ch in meta.chars() {
        offsets.push(offsets.last().copied().unwrap_or(0) + display_width(&ch.to_string()));
    }
    let start = usize::from(start);
    let end = start.saturating_add(usize::from(cells));
    rows.iter()
        .take(usize::from(lay.bottom - y))
        .enumerate()
        .filter_map(|(index, row)| {
            let row_start = offsets[row.first_raw];
            let left = start.max(row_start);
            let right = end
                .min(row_start.saturating_add(row.width.min(usize::from(width.saturating_sub(2)))));
            (right > left).then(|| {
                Rect::new(
                    2 + (left - row_start) as u16,
                    y + index as u16,
                    (right - left) as u16,
                    1,
                )
            })
        })
        .collect()
}

/// Paint the shared-content scroll indicator on the viewport's right edge. The
/// thumb reports the visible fraction and moves with the same row offset used to
/// render notes and steps.
fn paint_page_scrollbar(
    frame: &mut Frame<'_>,
    surface: Rect,
    hits: &mut QueueHitMap,
    lay: &TaskPageLayout,
    width: u16,
    scroll: usize,
    total_rows: usize,
) {
    let viewport = lay.notes_rows;
    if width == 0 || viewport == 0 || !scrollbar::needs_scrollbar(total_rows, viewport as usize) {
        return;
    }
    let track = Rect::new(width - 1, lay.notes_y, 1, viewport);
    scrollbar::paint(frame, local_rect(surface, track), scroll, total_rows);
    let zone = scrollbar::grab_zone(track);
    for row in 0..track.height {
        let jump = scrollbar::click_to_offset(row, track.height, total_rows, viewport as usize);
        hits.push(
            QueueHitTarget::PageScroll(jump),
            Rect::new(zone.x, track.y.saturating_add(row), zone.width, 1),
        );
    }
}

/// A page footer chooser stacks its options directly above the field being answered.
fn paint_page_form_dropdown(
    frame: &mut Frame<'_>,
    geo: &TierGeometry,
    surface: Rect,
    dropdown: FormDropdown<'_>,
    lay: &TaskPageLayout,
    meta: &str,
    hits: &mut QueueHitMap,
) {
    let width = geo.row_width;
    if width == 0 || dropdown.options.is_empty() {
        return;
    }
    // The dropdown anchors on the meta footer, which never moves with the steps,
    // and never opens while a field edit owns the page.
    let Some(meta_y) = lay.meta_y else {
        return;
    };
    let anchor = footer_field_rects(
        meta,
        &footer_rows(meta, width),
        lay,
        dropdown.anchor_x.saturating_sub(2),
        1,
        width,
    )
    .into_iter()
    .next();
    let anchor_y = anchor.map_or(meta_y, |area| area.y);
    let anchor_x = anchor.map_or(2, |area| area.x);
    let max_label = dropdown
        .options
        .iter()
        .map(|option| display_width(option))
        .max()
        .unwrap_or(0);
    let col_w = (max_label + 4).min(width as usize).max(8);
    let rows_fit = anchor_y.saturating_sub(1) as usize;
    let rows = rows_fit.min(dropdown.options.len());
    if rows == 0 {
        return;
    }
    let selected = dropdown
        .selected
        .min(dropdown.options.len().saturating_sub(1));
    // Keep the selection visible: window the options like the corner dropdown does.
    let scroll = if selected < rows {
        0
    } else {
        (selected + 1 - rows).min(dropdown.options.len() - rows)
    };
    // Options read top to bottom in list order, the last visible one directly above
    // the footer, so `Down` (the next option) moves the marker down the screen.
    let top = anchor_y - rows as u16;
    for (j, opt) in dropdown.options.iter().enumerate().skip(scroll).take(rows) {
        let y = top + (j - scroll) as u16;
        let marker = if j == selected { "▸ " } else { "  " };
        let body = present_line(&format!("{marker}{opt}"), col_w);
        let text = if display_width(&body) >= col_w {
            body
        } else {
            format!("{}{}", body, " ".repeat(col_w - display_width(&body)))
        };
        let x = anchor_x.min(width);
        let painted_width = u16::try_from(col_w)
            .unwrap_or(u16::MAX)
            .min(width.saturating_sub(x));
        put_line_at(
            frame,
            surface,
            Rect::new(x, y, painted_width, 1),
            &paint_bounded_line(&text, painted_width, style_plain()),
        );
        let area = Rect::new(x, y, painted_width, 1);
        hits.push(QueueHitTarget::FormDropdownOption(j), area);
        hits.push_copyable(area);
    }
}

/// One body line of a cleanup card. Fields share a label column with a hanging indent.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum CleanupCardLine {
    Text(String),
    /// A section break: the first thing dropped when the card is taller than the frame.
    Blank,
    Field {
        label: String,
        value: String,
    },
    /// One option: its key, then what it does, wrapped under the text. `index` is its place
    /// in the card's option list, and the line is that option's mouse target.
    Option {
        index: usize,
        key: &'static str,
        text: String,
        bold: bool,
        selected: bool,
    },
    /// The dim, right-aligned way out (`esc cancel`): the cancel target.
    Esc(String),
}

/// A cleanup card's title at three lengths. The question it asks (the counts, on a bulk card)
/// is never cut: when neither the full nor the short title fits the border, the card uses
/// `bare` and moves `question` to the first body line instead.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CleanupTitle {
    pub full: String,
    pub short: String,
    pub bare: String,
    pub question: String,
}

/// Where a painted cleanup card's option lines sit among its scrollable rows.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct CleanupLayout {
    /// Body rows the frame shows at once.
    pub capacity: usize,
    /// The first body row painted, after clamping and any scroll to the `▸` option.
    pub scroll: usize,
    /// Each option's first row and one past its last, in option order.
    pub options: Vec<(usize, usize)>,
}

struct CleanupCard<'a> {
    title: &'a CleanupTitle,
    lines: &'a [CleanupCardLine],
    scroll: usize,
    follow: bool,
}

/// Below this many value cells beside the label column, fields stack label over value.
const CLEANUP_MIN_VALUE_WIDTH: usize = 16;

fn wrapped_rows(text: &str, width: usize) -> Vec<String> {
    crate::ui::edit::wrap_text_lines(&crate::ui::terminal_text(text), width.max(1))
        .into_iter()
        .map(|row| row.into_owned())
        .collect()
}

/// One laid-out row of a cleanup card body.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct CleanupCardRow {
    pub text: String,
    pub bold: bool,
    pub dim: bool,
    /// The option this row belongs to (any of its wrapped rows).
    pub option: Option<usize>,
    /// The `esc` line.
    pub esc: bool,
}

impl CleanupCardRow {
    fn plain(text: String) -> Self {
        Self {
            text,
            bold: false,
            dim: false,
            option: None,
            esc: false,
        }
    }
}

/// Lay a cleanup card's body out at `width` cells: labels in one fixed column, values wrapped
/// with a hanging indent, or stacked label then indented value when the column leaves too
/// little room; options wrapped under their text column. Never truncates.
pub(crate) fn cleanup_card_layout(lines: &[CleanupCardLine], width: usize) -> Vec<CleanupCardRow> {
    let label_w = lines
        .iter()
        .filter_map(|line| match line {
            CleanupCardLine::Field { label, .. } => Some(display_width(label)),
            _ => None,
        })
        .max()
        .unwrap_or(0);
    let stacked = width < label_w + 2 + CLEANUP_MIN_VALUE_WIDTH;
    let mut rows = Vec::new();
    let plain = |rows: &mut Vec<CleanupCardRow>, texts: Vec<String>| {
        rows.extend(texts.into_iter().map(CleanupCardRow::plain));
    };
    for line in lines {
        match line {
            CleanupCardLine::Blank => rows.push(CleanupCardRow::plain(String::new())),
            CleanupCardLine::Text(text) => plain(&mut rows, wrapped_rows(text, width)),
            CleanupCardLine::Field { label, value } if stacked => {
                if !label.is_empty() {
                    plain(&mut rows, wrapped_rows(label, width));
                }
                let indent = 2.min(width.saturating_sub(1));
                plain(
                    &mut rows,
                    wrapped_rows(value, width - indent)
                        .into_iter()
                        .map(|row| format!("{}{row}", " ".repeat(indent)))
                        .collect(),
                );
            }
            CleanupCardLine::Field { label, value } => {
                let gutter = " ".repeat(label_w + 2);
                let texts = wrapped_rows(value, width - label_w - 2)
                    .into_iter()
                    .enumerate()
                    .map(|(index, row)| {
                        if index == 0 {
                            let pad = " ".repeat(label_w - display_width(label));
                            format!("{label}{pad}  {row}")
                        } else {
                            format!("{gutter}{row}")
                        }
                    })
                    .collect();
                plain(&mut rows, texts);
            }
            CleanupCardLine::Option {
                index,
                key,
                text,
                bold,
                selected,
            } => {
                let marker = if *selected { "▸ " } else { "  " };
                let column = (display_width(marker) + display_width(key) + 2).min(width / 2);
                let gutter = " ".repeat(column);
                for (row_index, row) in wrapped_rows(text, width.saturating_sub(column))
                    .into_iter()
                    .enumerate()
                {
                    let text = if row_index == 0 {
                        format!("{marker}{key}  {row}")
                    } else {
                        format!("{gutter}{row}")
                    };
                    rows.push(CleanupCardRow {
                        text,
                        bold: *bold,
                        dim: false,
                        option: Some(*index),
                        esc: false,
                    });
                }
            }
            CleanupCardLine::Esc(label) => {
                let pad = width.saturating_sub(display_width(label));
                for (row_index, row) in wrapped_rows(label, width).into_iter().enumerate() {
                    rows.push(CleanupCardRow {
                        text: if row_index == 0 {
                            format!("{}{row}", " ".repeat(pad))
                        } else {
                            row
                        },
                        bold: false,
                        dim: true,
                        option: None,
                        esc: true,
                    });
                }
            }
        }
    }
    rows
}

fn paint_cleanup_card(
    frame: &mut Frame<'_>,
    geo: &TierGeometry,
    surface: Rect,
    card: CleanupCard<'_>,
    hits: &mut QueueHitMap,
) {
    if geo.row_width == 0 {
        return;
    }
    let bounds = Rect::new(0, 0, geo.row_width, geo.height);
    let pad: u16 = if geo.tier == Tier::Compact { 0 } else { 1 };
    let card_w = modal_card_width(geo, bounds, 24);
    // Room inside the side borders; the title keeps its rule and `[x]`.
    let inner = usize::from(card_w.saturating_sub(2));
    // Room for the title beside its rule and `[x]`, keeping three cells for a scroll marker.
    let title_budget = inner.saturating_sub(9);
    let fits = |title: &str| display_width(title) + 3 <= title_budget;
    let (base_title, question) = if fits(&card.title.full) {
        (card.title.full.as_str(), None)
    } else if fits(&card.title.short) {
        (card.title.short.as_str(), None)
    } else {
        (
            card.title.bare.as_str(),
            Some(CleanupCardLine::Text(card.title.question.clone()))
                .filter(|_| !card.title.question.is_empty()),
        )
    };
    let wrap_width = usize::from(card_w.saturating_sub(2 + 2 * pad).max(1));
    let lines: Vec<CleanupCardLine> = question
        .into_iter()
        .chain(card.lines.iter().cloned())
        .collect();
    let capacity = usize::from(
        bounds
            .height
            .saturating_sub(modal_chrome_rows(geo.tier, false)),
    );
    // A card taller than the frame drops its section breaks before it scrolls.
    let mut rows = cleanup_card_layout(&lines, wrap_width);
    if rows.len() > capacity {
        let packed: Vec<CleanupCardLine> = lines
            .iter()
            .filter(|line| **line != CleanupCardLine::Blank)
            .cloned()
            .collect();
        rows = cleanup_card_layout(&packed, wrap_width);
    }
    let max_scroll = rows.len().saturating_sub(capacity);
    hits.cleanup_max_scroll = Some(max_scroll);
    let mut options: Vec<(usize, usize)> = Vec::new();
    for (index, row) in rows.iter().enumerate() {
        let Some(option) = row.option else {
            continue;
        };
        if options.len() <= option {
            options.resize(option + 1, (index, index));
            options[option] = (index, index + 1);
        } else {
            options[option].1 = index + 1;
        }
    }
    let mut scroll = card.scroll.min(max_scroll);
    if card.follow {
        let selected = card.lines.iter().find_map(|line| match line {
            CleanupCardLine::Option {
                index,
                selected: true,
                ..
            } => Some(*index),
            _ => None,
        });
        if let Some(&(start, end)) = selected.and_then(|index| options.get(index)) {
            // Show the whole `▸` option, or its first rows when it is taller than the frame.
            if start < scroll {
                scroll = start;
            } else if end > scroll + capacity {
                scroll = end.saturating_sub(capacity).min(start).min(max_scroll);
            }
        }
    }
    hits.cleanup_layout = Some(CleanupLayout {
        capacity,
        scroll,
        options,
    });
    let window: Vec<&CleanupCardRow> = rows.iter().skip(scroll).take(capacity).collect();
    let title =
        titled_with_scroll_marker(base_title, scroll > 0, scroll + window.len() < rows.len());
    let content = paint_modal_card(
        frame,
        geo,
        surface,
        bounds,
        ModalCardSpec {
            title: &title,
            content_rows: u16::try_from(window.len()).unwrap_or(u16::MAX),
            min_content_width: 24,
            legend: &[],
            dismiss: None,
            legend_hits: None,
        },
        hits,
    );
    for (row, line) in window.iter().enumerate().take(content.height as usize) {
        let style = if line.bold {
            style_bold()
        } else if line.dim {
            style_dim()
        } else {
            style_plain()
        };
        let area = Rect::new(content.x, content.y + row as u16, content.width, 1);
        put_line_at(
            frame,
            surface,
            area,
            &paint_bounded_line(&line.text, content.width, style),
        );
        if let Some(option) = line.option {
            hits.push(QueueHitTarget::CleanupOption(option), area);
        } else if line.esc {
            let label = line.text.trim_start();
            let width = u16::try_from(display_width(label))
                .unwrap_or(u16::MAX)
                .min(content.width);
            hits.push(
                QueueHitTarget::ModalClose,
                Rect::new(
                    content.x + content.width.saturating_sub(width),
                    area.y,
                    width,
                    1,
                ),
            );
        }
    }
}

const BLOCK_CARD_FOOTER: &[VerbEntry<'static>] = &[
    VerbEntry {
        key: "enter",
        label: "block",
        shed: 0,
    },
    VerbEntry {
        key: "tab",
        label: "next field",
        shed: 1,
    },
    VerbEntry {
        key: "esc",
        label: "cancel",
        shed: 0,
    },
];

const BLOCK_EDIT_FOOTER: &[VerbEntry<'static>] = &[
    VerbEntry {
        key: "enter",
        label: "save",
        shed: 0,
    },
    VerbEntry {
        key: "tab",
        label: "next field",
        shed: 1,
    },
    VerbEntry {
        key: "esc",
        label: "cancel",
        shed: 0,
    },
];

const REVIEW_CARD_FOOTER: &[VerbEntry<'static>] = &[
    VerbEntry {
        key: "enter",
        label: "review",
        shed: 0,
    },
    VerbEntry {
        key: "shift+enter",
        label: "new check",
        shed: 1,
    },
    VerbEntry {
        key: "tab",
        label: "next field",
        shed: 1,
    },
    VerbEntry {
        key: "esc",
        label: "cancel",
        shed: 0,
    },
];

const REVIEW_EDIT_FOOTER: &[VerbEntry<'static>] = &[
    VerbEntry {
        key: "enter",
        label: "save",
        shed: 0,
    },
    VerbEntry {
        key: "shift+enter",
        label: "new check",
        shed: 1,
    },
    VerbEntry {
        key: "tab",
        label: "next field",
        shed: 1,
    },
    VerbEntry {
        key: "esc",
        label: "cancel",
        shed: 0,
    },
];

/// Wrapped rows of the block or review card body, with the caret's (row, column) when focused.
pub(crate) fn block_card_rows(
    card: &BlockCardPaint,
    width: usize,
) -> (Vec<Line<'static>>, Option<(u16, u16)>) {
    const LABEL: usize = 7;
    let value_width = width.saturating_sub(LABEL).max(1);
    let mut rows: Vec<Line<'static>> = Vec::new();
    let mut caret = None;
    let label_style = |focused: bool| if focused { style_bold() } else { style_dim() };
    let field = |rows: &mut Vec<Line<'static>>,
                 caret: &mut Option<(u16, u16)>,
                 label: &str,
                 value: &str,
                 placeholder: &str,
                 focused: bool,
                 cursor: usize| {
        let buffer = crate::ui::edit::EditBuffer::new(value, cursor);
        let (wrapped, cursor_row, cursor_col) =
            crate::ui::edit::wrapped_edit_rows(&buffer, value_width);
        if focused {
            *caret = Some((
                u16::try_from(rows.len() + cursor_row).unwrap_or(u16::MAX),
                u16::try_from(LABEL + cursor_col).unwrap_or(u16::MAX),
            ));
        }
        for (index, row) in wrapped.iter().enumerate() {
            let lead = if index == 0 {
                format!("{label:<LABEL$}")
            } else {
                " ".repeat(LABEL)
            };
            let (text, style) = if value.is_empty() && !focused {
                (placeholder.to_string(), style_dim())
            } else {
                (row.clone(), style_plain())
            };
            rows.push(Line::from(vec![
                Span::styled(lead, label_style(focused)),
                Span::styled(text, style),
            ]));
        }
    };
    let on_row = |rows: &mut Vec<Line<'static>>,
                  caret: &mut Option<(u16, u16)>,
                  focus: usize,
                  kinds: [&str; 3]| {
        let mut on_spans = vec![
            Span::styled(
                format!("{:<LABEL$}", "on"),
                label_style(card.focus == focus),
            ),
            Span::styled("‹ ".to_string(), style_dim()),
        ];
        for (index, kind) in kinds.into_iter().enumerate() {
            if index > 0 {
                on_spans.push(Span::styled(" · ".to_string(), style_dim()));
            }
            let style = if kind == card.on_kind {
                style_bold().add_modifier(Modifier::UNDERLINED)
            } else {
                style_dim()
            };
            on_spans.push(Span::styled(kind.to_string(), style));
        }
        on_spans.push(Span::styled(" ›".to_string(), style_dim()));
        rows.push(Line::from(on_spans));
        if card.on_kind != "you" {
            let placeholder = match card.on_kind {
                "task" => "task number, like T12",
                "agent" => "agent profile, like pi",
                _ => "what it waits on",
            };
            field(
                rows,
                caret,
                "",
                &card.on_text,
                placeholder,
                card.focus == focus,
                card.cursor,
            );
        } else if card.focus == focus {
            *caret = Some((
                u16::try_from(rows.len() - 1).unwrap_or(u16::MAX),
                u16::try_from(LABEL).unwrap_or(u16::MAX),
            ));
        }
    };
    if card.review {
        field(
            &mut rows,
            &mut caret,
            "done",
            &card.done,
            "what was done",
            card.focus == 0,
            card.cursor,
        );
        field(
            &mut rows,
            &mut caret,
            "check",
            &card.checks,
            "one per line",
            card.focus == 1,
            card.cursor,
        );
        field(
            &mut rows,
            &mut caret,
            "next",
            &card.next,
            "optional",
            card.focus == 2,
            card.cursor,
        );
        on_row(&mut rows, &mut caret, 3, ["you", "agent", "other"]);
    } else {
        field(
            &mut rows,
            &mut caret,
            "why",
            &card.why,
            "optional",
            card.focus == 0,
            card.cursor,
        );
        on_row(&mut rows, &mut caret, 1, ["you", "task", "other"]);
        field(
            &mut rows,
            &mut caret,
            "needs",
            &card.needs,
            "optional",
            card.focus == 2,
            card.cursor,
        );
    }
    if let Some(refusal) = card.refusal.as_deref() {
        for row in crate::ui::edit::wrap_text_lines(refusal, width.max(1)) {
            rows.push(Line::from(Span::styled(row.into_owned(), style_bold())));
        }
    }
    (rows, caret)
}

fn paint_block_card(
    frame: &mut Frame<'_>,
    geo: &TierGeometry,
    surface: Rect,
    card: &BlockCardPaint,
    hits: &mut QueueHitMap,
) {
    if geo.row_width == 0 {
        return;
    }
    let bounds = Rect::new(0, 0, geo.row_width, geo.height);
    let pad: u16 = if geo.tier == Tier::Compact { 0 } else { 1 };
    let content_width = modal_card_width(geo, bounds, 0).saturating_sub(2 + 2 * pad);
    let (rows, caret) = block_card_rows(card, content_width as usize);
    let content = paint_modal_card(
        frame,
        geo,
        surface,
        bounds,
        ModalCardSpec {
            title: &card.title,
            content_rows: u16::try_from(rows.len()).unwrap_or(u16::MAX),
            min_content_width: 0,
            legend: match (card.review, card.edit) {
                (true, true) => REVIEW_EDIT_FOOTER,
                (true, false) => REVIEW_CARD_FOOTER,
                (false, true) => BLOCK_EDIT_FOOTER,
                (false, false) => BLOCK_CARD_FOOTER,
            },
            dismiss: None,
            legend_hits: None,
        },
        hits,
    );
    if content.width == 0 || content.height == 0 {
        return;
    }
    for (offset, line) in rows.into_iter().enumerate() {
        let Ok(offset) = u16::try_from(offset) else {
            break;
        };
        if offset >= content.height {
            break;
        }
        put_line_at(
            frame,
            surface,
            Rect::new(content.x, content.y + offset, content.width, 1),
            &bound_line(line, content.width as usize),
        );
    }
    if let Some((row, column)) = caret.filter(|(row, _)| *row < content.height) {
        place_edit_cursor_at(frame, local_rect(surface, content), row, column);
    }
}

/// The picker footer while the title editor is open on one of its rows.
const PROJECT_TITLE_EDIT_FOOTER: &[VerbEntry<'static>] = &[
    VerbEntry {
        key: "enter",
        label: "save title",
        shed: 0,
    },
    VerbEntry {
        key: "esc",
        label: "cancel",
        shed: 0,
    },
];

/// What one scope dropdown paints.
struct ScopeDropdownPaint<'a> {
    options: &'a [String],
    selected: usize,
    tabs: Option<PickerTabsPaint>,
    title_override: Option<&'a str>,
    query: Option<&'a str>,
    legend: Option<&'static [VerbEntry<'static>]>,
    /// The project title editor on the highlighted row: its draft and cursor.
    editing: Option<(&'a str, usize)>,
}

/// The board's `P` project-scope picker: a centered modal card, not the chip-anchored
/// dropdown this used to paint. [`paint_page_form_dropdown`] (the task-page form's own
/// scope control) is a separate, unrelated painter and keeps its chip-anchored panel.
fn paint_scope_dropdown(
    frame: &mut Frame<'_>,
    geo: &TierGeometry,
    surface: Rect,
    paint: ScopeDropdownPaint<'_>,
    hits: &mut QueueHitMap,
) {
    let ScopeDropdownPaint {
        options,
        selected,
        tabs,
        title_override,
        query,
        legend,
        editing,
    } = paint;
    if geo.row_width == 0 || (tabs.is_none() && title_override.is_none() && options.is_empty()) {
        return;
    }
    let tabs_rows = usize::from(tabs.is_some());
    // Search owns a visible menu even when nothing matches, so its query can be
    // corrected or dismissed. Archived lists also retain their empty-state row.
    let empty_state = options.is_empty();
    // Help/project-scope have nothing worth preserving underneath (no query row like the
    // palette), so the full frame is the ceiling: a narrow compact terminal gets every row
    // the border+footer would otherwise leave idle.
    let bounds = Rect::new(0, 0, geo.row_width, geo.height);
    // Derived from the same chrome math `paint_modal_card` itself uses (see the palette's
    // identical comment) so the window this picks always matches what actually paints.
    let capacity = bounds
        .height
        .saturating_sub(modal_chrome_rows(geo.tier, true));
    // The tab row and the dim rule under it (AC-37) share the card's content area with
    // the list, so both come off the capacity or the last row is clipped.
    let list_capacity = (capacity.max(1) as usize).saturating_sub(tabs_rows * 2);
    let max_n = if geo.tier == Tier::Compact {
        list_capacity.max(1)
    } else {
        options.len().min(12).min(list_capacity.max(1))
    };
    let rows = if empty_state {
        1
    } else {
        max_n.min(options.len())
    };
    let selected = selected.min(options.len().saturating_sub(1));
    let scroll = if selected < rows {
        0
    } else {
        (selected + 1 - rows).min(options.len() - rows)
    };
    let above = scroll > 0;
    let below = scroll + rows < options.len();
    let sort_label;
    let project_footer;
    let legend = match (legend, tabs) {
        (Some(legend), _) => legend,
        // Every tabbed filter and view picker takes the same keys, so one legend.
        (None, Some(PickerTabsPaint::Filter { .. } | PickerTabsPaint::DeskFilter { .. })) => {
            FILTER_PICKER_FOOTER
        }
        (
            None,
            Some(PickerTabsPaint::Project {
                archived_active,
                sort,
                ..
            }),
        ) => {
            sort_label = format!("sort: {sort}");
            project_footer = project_picker_footer(archived_active, &sort_label);
            &project_footer
        }
        (None, None) => SCOPE_FOOTER,
    };
    let default_title = "project";
    let base_title = title_override.unwrap_or(default_title);
    let title = match query {
        Some(query) if !query.is_empty() => {
            titled_with_scroll_marker(&format!("{base_title}: {query}"), above, below)
        }
        _ => titled_with_scroll_marker(base_title, above, below),
    };

    let content = paint_modal_card(
        frame,
        geo,
        surface,
        bounds,
        ModalCardSpec {
            title: &title,
            content_rows: (rows + tabs_rows + usize::from(tabs.is_some())) as u16,
            // The project picker widens to hold its whole footer, sort included, while the
            // frame has room; a narrower frame sheds footer entries instead. It is measured
            // with the longest order, so `s` never resizes the card.
            min_content_width: if matches!(tabs, Some(PickerTabsPaint::Project { .. })) {
                let widest = crate::ui::queue::ProjectSort::ALL
                    .iter()
                    .map(|sort| display_width(sort.label()))
                    .max()
                    .unwrap_or(0);
                let cells: usize = legend
                    .iter()
                    .map(|entry| {
                        let label = if entry.key == "s" {
                            widest + display_width("sort: ")
                        } else {
                            display_width(entry.label)
                        };
                        display_width(entry.key) + 1 + label
                    })
                    .sum::<usize>()
                    + 3 * legend.len().saturating_sub(1);
                cells.min(u16::MAX as usize) as u16
            } else if title_override.is_some() {
                options
                    .iter()
                    .map(|option| display_width(option) + 2)
                    .max()
                    .unwrap_or(0)
                    // A Filter tab row (` threads · @assignees `, or the desk's
                    // ` threads · projects · @assignees `) is never clipped.
                    .max(match tabs {
                        Some(PickerTabsPaint::Filter { .. }) => 22,
                        Some(PickerTabsPaint::DeskFilter { .. }) => 33,
                        _ => 0,
                    })
                    .min(u16::MAX as usize) as u16
            } else {
                0
            },
            legend,
            dismiss: None,
            legend_hits: None,
        },
        hits,
    );
    if content.width == 0 || content.height == 0 {
        return;
    }
    // The picker's tab row (`projects · archived (n)`, `threads · @assignees`, or the desk
    // filter's `threads · projects · @assignees`), active bold, inactive dim.
    if let Some(tabs) = tabs {
        let y = content.y;
        use crate::ui::board::FilterTab;
        let filter_tab = |tab: FilterTab, active: bool| {
            let label = match tab {
                FilterTab::Threads => " threads ",
                FilterTab::Projects => " projects ",
                FilterTab::Assignees => " @assignees ",
            };
            (
                label.to_string(),
                active,
                QueueHitTarget::ListPickerTab(tab),
            )
        };
        let cells: Vec<(String, bool, QueueHitTarget)> = match tabs {
            PickerTabsPaint::Project {
                archived_active,
                archived_count,
                ..
            } => vec![
                (
                    " projects ".to_string(),
                    !archived_active,
                    QueueHitTarget::PickerTab(crate::ui::board::PickerTab::Main),
                ),
                (
                    format!(" archived ({archived_count}) "),
                    archived_active,
                    QueueHitTarget::PickerTab(crate::ui::board::PickerTab::Archived),
                ),
            ],
            PickerTabsPaint::Filter {
                second,
                second_active,
            } => vec![
                filter_tab(FilterTab::Threads, !second_active),
                filter_tab(second, second_active),
            ],
            PickerTabsPaint::DeskFilter { active } => [
                FilterTab::Threads,
                FilterTab::Projects,
                FilterTab::Assignees,
            ]
            .into_iter()
            .map(|tab| filter_tab(tab, tab == active))
            .collect(),
        };
        let mut spans = Vec::new();
        let mut x = content.x;
        for (index, (label, active, hit)) in cells.into_iter().enumerate() {
            if index > 0 {
                spans.push(Span::styled("·".to_string(), style_dim()));
                x = x.saturating_add(1);
            }
            let width = display_width(&label) as u16;
            hits.push(hit, Rect::new(x, y, width, 1));
            x = x.saturating_add(width);
            spans.push(Span::styled(
                label,
                if active { style_bold() } else { style_dim() },
            ));
        }
        put_line_at(
            frame,
            surface,
            Rect::new(content.x, y, content.width, 1),
            &Line::from(spans),
        );
    }
    // AC-37: a dim rule row sits directly under the picker's tabs row, like the
    // board's rule under its tabs.
    let rule_rows = usize::from(tabs.is_some());
    if tabs.is_some() {
        let y = content.y.saturating_add(1);
        let rule = "\u{2500}".repeat(content.width as usize);
        put_line_at(
            frame,
            surface,
            Rect::new(content.x, y, content.width, 1),
            &Line::from(Span::styled(rule, style_dim())),
        );
    }
    if empty_state {
        let y = content.y.saturating_add((tabs_rows + rule_rows) as u16);
        put_line_at(
            frame,
            surface,
            Rect::new(content.x, y, content.width, 1),
            &paint_bounded_line(
                if matches!(tabs, Some(PickerTabsPaint::Project { .. })) {
                    "  no archived projects"
                } else {
                    "  no matching options"
                },
                content.width,
                style_dim(),
            ),
        );
        return;
    }
    let paintable = rows.min((content.height as usize).saturating_sub(tabs_rows + rule_rows));
    for (j, opt) in options.iter().enumerate().skip(scroll).take(paintable) {
        let y = content
            .y
            .saturating_add((tabs_rows + rule_rows) as u16)
            .saturating_add((j - scroll) as u16);
        let marker = if j == selected { "▸ " } else { "  " };
        let rect = Rect::new(content.x, y, content.width, 1);
        if let Some((draft, cursor)) = editing.filter(|_| j == selected) {
            // The highlighted row is the title editor: the draft windowed round its cursor,
            // with the terminal's own cursor in it.
            let marker_w = display_width(marker);
            let room = (content.width as usize).saturating_sub(marker_w).max(1);
            let buffer = crate::ui::edit::EditBuffer::new(draft, cursor);
            let (window, column) = crate::ui::edit::escaped_line_window(&buffer, room);
            put_line_at(
                frame,
                surface,
                rect,
                &paint_bounded_line(&format!("{marker}{window}"), content.width, style_bold()),
            );
            crate::ui::edit::place_edit_cursor(
                frame,
                Rect::new(
                    surface.x.saturating_add(rect.x),
                    surface.y.saturating_add(rect.y),
                    rect.width,
                    1,
                ),
                (marker_w as u16).saturating_add(column),
            );
            continue;
        }
        let text = format!("{marker}{opt}");
        let style = if j == selected {
            style_reverse()
        } else {
            style_plain()
        };
        put_line_at(
            frame,
            surface,
            rect,
            &paint_bounded_line(&text, content.width, style),
        );
        // `j` remains the source index after windowing, so a click selects the same option
        // Up/Down plus Enter would confirm rather than its position within this paint slice.
        // Every searchable list picker names itself; only the project picker does not.
        if title_override.is_some() {
            hits.push(QueueHitTarget::ListPickerOption(j), rect);
        } else {
            hits.push(QueueHitTarget::ProjectOption(j), rect);
        }
        hits.push_copyable(rect);
    }
}

/// What the task picker paints: its rows are the pinned tasks followed by the matches, in
/// the model's visible order.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AfterPickerPaint<'a> {
    /// `T5 runs after`.
    pub title: &'a str,
    pub query: &'a str,
    pub rows: &'a [String],
    /// How many leading rows are pinned tasks.
    pub pinned_rows: usize,
    pub selected: usize,
}

/// The task picker's legend.
const AFTER_PICKER_FOOTER: &[VerbEntry<'static>] = &[
    VerbEntry {
        key: "enter",
        label: "pin",
        shed: 0,
    },
    VerbEntry {
        key: "ctrl+x",
        label: "clear",
        shed: 1,
    },
    VerbEntry {
        key: "shift+enter",
        label: "save",
        shed: 0,
    },
];

/// The match window keeps this many rows whatever the match count, so the card holds one
/// size while the query changes.
const AFTER_PICKER_MATCH_ROWS: usize = 8;

/// The task picker card: the query row, the pinned block, then a fixed-height match window
/// with a scroll bar when the matches overflow it. Long rows wrap inside the card, never
/// clipped. Every painted line is a `ListPickerOption` hit for its row, in visible order.
fn paint_after_picker(
    frame: &mut Frame<'_>,
    geo: &TierGeometry,
    surface: Rect,
    picker: &AfterPickerPaint<'_>,
    hits: &mut QueueHitMap,
) {
    if geo.row_width == 0 || geo.height == 0 {
        return;
    }
    let bounds = Rect::new(0, 0, geo.row_width, geo.height);
    let capacity = bounds
        .height
        .saturating_sub(modal_chrome_rows(geo.tier, true)) as usize;
    // The query row and the two rules around the pinned block.
    let fixed = 3;
    let avail = capacity.saturating_sub(fixed).max(2);
    // The same content width `paint_modal_card` carves out below.
    let pad: u16 = if geo.tier == Tier::Compact { 0 } else { 1 };
    let width = modal_card_width(geo, bounds, 0).saturating_sub(2 + 2 * pad) as usize;
    let pinned_rows = picker.pinned_rows.min(picker.rows.len());
    let selected = picker.selected.min(picker.rows.len().saturating_sub(1));
    // A row's wrapped lines; the first two cells carry the `▸ ` marker, and a pinned row's
    // continuation lines indent under its text, past the `✓ `.
    let wrap = |index: usize, row_width: usize| -> Vec<String> {
        let label = &picker.rows[index];
        let (tick, text) = match label.strip_prefix("✓ ") {
            Some(text) => ("✓ ", text),
            None => ("", label.as_str()),
        };
        let indent = if tick.is_empty() { "" } else { "  " };
        let room = row_width.saturating_sub(2 + display_width(tick)).max(1);
        let mut lines: Vec<String> = crate::ui::edit::wrap_text_lines(text, room)
            .into_iter()
            .enumerate()
            .map(|(part, row)| {
                let lead = if part == 0 { tick } else { indent };
                format!("{lead}{}", row)
            })
            .collect();
        if lines.is_empty() {
            lines.push(tick.to_string());
        }
        lines
    };
    let pinned: Vec<Vec<String>> = (0..pinned_rows).map(|index| wrap(index, width)).collect();
    // Nothing pinned still shows one row, saying so.
    let pinned_total = pinned.iter().map(Vec::len).sum::<usize>().max(1);
    let match_window = AFTER_PICKER_MATCH_ROWS
        .min(avail.saturating_sub(pinned_total.min(avail - 1)))
        .max(1);
    let pinned_shown = pinned_total.min(avail.saturating_sub(match_window)).max(1);
    let match_rows = pinned_rows..picker.rows.len();
    let mut matches: Vec<Vec<String>> =
        match_rows.clone().map(|index| wrap(index, width)).collect();
    let mut match_total: usize = matches.iter().map(Vec::len).sum();
    let overflow = scrollbar::needs_scrollbar(match_total, match_window);
    let match_width = if overflow {
        width.saturating_sub(usize::from(scrollbar::SCROLLBAR_RESERVE_COLS))
    } else {
        width
    };
    if overflow {
        matches = match_rows.map(|index| wrap(index, match_width)).collect();
        match_total = matches.iter().map(Vec::len).sum();
    }
    let pinned_start = after_window_start(
        &pinned.iter().map(Vec::len).collect::<Vec<_>>(),
        (selected < pinned_rows).then_some(selected),
        pinned_shown,
    );
    let match_counts: Vec<usize> = matches.iter().map(Vec::len).collect();
    let match_start = after_window_start(
        &match_counts,
        selected.checked_sub(pinned_rows),
        match_window,
    );

    let content = paint_modal_card(
        frame,
        geo,
        surface,
        bounds,
        ModalCardSpec {
            title: picker.title,
            content_rows: (fixed + pinned_shown + match_window) as u16,
            min_content_width: 0,
            legend: AFTER_PICKER_FOOTER,
            dismiss: None,
            legend_hits: None,
        },
        hits,
    );
    if content.width == 0 || content.height == 0 {
        return;
    }
    let width = content.width;
    let row_rect = |offset: usize| Rect::new(content.x, content.y + offset as u16, width, 1);
    let fits = |offset: usize| offset < content.height as usize;

    // `> query` with the caret after it; an empty query says what to type.
    let query_line = if picker.query.is_empty() {
        Line::from(vec![
            Span::styled("> ".to_string(), style_bold()),
            Span::styled("type a number or words".to_string(), style_dim()),
        ])
    } else {
        paint_bounded_line(&format!("> {}", picker.query), width, style_bold())
    };
    put_line_at(frame, surface, row_rect(0), &query_line);
    let caret = 2 + display_width(picker.query);
    place_edit_cursor_at(
        frame,
        local_rect(surface, row_rect(0)),
        0,
        u16::try_from(caret).unwrap_or(u16::MAX),
    );

    let rule = |frame: &mut Frame<'_>, offset: usize| {
        if fits(offset) {
            put_line_at(
                frame,
                surface,
                row_rect(offset),
                &Line::from(Span::styled("─".repeat(width as usize), style_dim())),
            );
        }
    };
    rule(frame, 1);
    let mut offset = 2usize;

    // Paint rows from `start` into `window` lines at `top`, each line a hit for its row.
    let mut paint_rows = |frame: &mut Frame<'_>,
                          top: usize,
                          window: usize,
                          first_index: usize,
                          rows: &[Vec<String>],
                          start: usize,
                          text_width: u16| {
        let mut line = 0usize;
        for (slot, lines) in rows.iter().enumerate().skip(start) {
            let index = first_index + slot;
            let is_selected = index == selected;
            let style = if is_selected {
                style_reverse()
            } else {
                style_plain()
            };
            for (part, text) in lines.iter().enumerate() {
                if line >= window || !fits(top + line) {
                    return;
                }
                let marker = match (part, is_selected) {
                    (0, true) => "▸ ",
                    _ => "  ",
                };
                let rect = Rect::new(content.x, content.y + (top + line) as u16, text_width, 1);
                put_line_at(
                    frame,
                    surface,
                    rect,
                    &paint_bounded_line(&format!("{marker}{text}"), text_width, style),
                );
                hits.push(QueueHitTarget::ListPickerOption(index), rect);
                hits.push_copyable(rect);
                line += 1;
            }
        }
    };
    if pinned_rows == 0 {
        if fits(offset) {
            put_line_at(
                frame,
                surface,
                row_rect(offset),
                &paint_bounded_line("  nothing selected", width, style_dim()),
            );
        }
    } else {
        paint_rows(frame, offset, pinned_shown, 0, &pinned, pinned_start, width);
    }
    offset += pinned_shown;
    rule(frame, offset);
    offset += 1;

    if matches.is_empty() && !picker.query.trim().is_empty() && fits(offset) {
        put_line_at(
            frame,
            surface,
            row_rect(offset),
            &paint_bounded_line("  no matching tasks", width, style_dim()),
        );
    }
    paint_rows(
        frame,
        offset,
        match_window,
        pinned_rows,
        &matches,
        match_start,
        u16::try_from(match_width).unwrap_or(width),
    );
    if overflow {
        let shown = match_window.min((content.height as usize).saturating_sub(offset));
        let track = Rect::new(
            content.x + width.saturating_sub(1),
            content.y + offset as u16,
            1,
            shown as u16,
        );
        let scroll = match_counts[..match_start].iter().sum();
        scrollbar::paint(frame, local_rect(surface, track), scroll, match_total);
    }
}

/// The first row a task-picker window paints so the `selected` row's lines all fit in
/// `window` lines below it; `counts` are each row's wrapped line counts.
fn after_window_start(counts: &[usize], selected: Option<usize>, window: usize) -> usize {
    let Some(selected) = selected.filter(|index| *index < counts.len()) else {
        return 0;
    };
    let mut start = 0;
    while start < selected && counts[start..=selected].iter().sum::<usize>() > window {
        start += 1;
    }
    start
}

enum ListRow {
    Blank,
    /// Section header row for NEEDS YOU, IN MOTION, ON DECK and the drawer.
    Header(SectionKind, usize, Line<'static>),
    /// The done drawer's archived group header (sticky, selectable, hits map to the
    /// toggle intent). Selection styling is baked into the line.
    ArchivedHeader {
        line: Line<'static>,
    },
    /// The ON DECK inbox group header (sticky, selectable, hits map to the toggle).
    InboxHeader {
        line: Line<'static>,
    },
    /// A group sub-header inside a status section (always selectable; a click selects it, a
    /// double-click opens its board or folds it).
    GroupHeader {
        id: Uuid,
        line: Line<'static>,
    },
    /// One selectable projects index row (navigation, never a task). The selected
    /// marker is baked into the line.
    ProjectRow {
        index: usize,
        line: Line<'static>,
    },
    /// Dim header row of the projects index's count columns.
    IndexHeader(Line<'static>),
    Hint(Line<'static>),
    Task {
        id: Uuid,
        line: Line<'static>,
        /// Exact first-line identifier cells, if this persisted task has one.
        identifier: Option<(u16, u16)>,
        /// First copyable content column, past indent + glyph.
        content_x: u16,
        /// Content width (identifier + title on the first line, title only on continuations).
        content_width: u16,
    },
    /// A task row counted but not yet built; the painter builds it before showing it.
    Unbuilt {
        id: Uuid,
    },
    /// Read-only accordion content under a task, full-width and un-hit-tested.
    Detail {
        line: Line<'static>,
        /// First column past the peek `│` gutter.
        content_x: u16,
        content_width: u16,
    },
}

impl ListRow {
    /// The task a task row (built or not) belongs to.
    fn task_id(&self) -> Option<Uuid> {
        match self {
            ListRow::Task { id, .. } | ListRow::Unbuilt { id } => Some(*id),
            _ => None,
        }
    }

    fn is_sticky_header(&self) -> bool {
        matches!(
            self,
            ListRow::Header(..) | ListRow::ArchivedHeader { .. } | ListRow::IndexHeader(_)
        )
    }
}

/// The first painted line of the task the pin belongs to: its `▸` title line. The pin is the
/// last line of a task's block (title, live line) or of the peek under it; any other row (a
/// header, a project row) is its own head.
fn pinned_head(rows: &[ListRow], pin: Option<usize>) -> Option<usize> {
    let mut head = pin?;
    while head > 0 && matches!(rows[head], ListRow::Detail { .. }) {
        head -= 1;
    }
    let Some(id) = rows[head].task_id() else {
        return pin;
    };
    while head > 0 && rows[head - 1].task_id() == Some(id) {
        head -= 1;
    }
    Some(head)
}

/// Last section header strictly above `scroll`. None when `scroll` is already on a header
/// (that header is naturally at the top) or nothing has been scrolled past.
fn sticky_header_at(rows: &[ListRow], scroll: usize) -> Option<usize> {
    if scroll == 0 || rows.is_empty() {
        return None;
    }
    let scroll = scroll.min(rows.len());
    if scroll < rows.len() && rows[scroll].is_sticky_header() {
        return None;
    }
    rows[..scroll]
        .iter()
        .rposition(|row| row.is_sticky_header())
}

/// Rows the viewport spends on a blank-under-tabs gap and a pinned header.
fn header_chrome_rows(rows: &[ListRow], scroll: usize) -> usize {
    if sticky_header_at(rows, scroll).is_some() {
        2
    } else if rows.get(scroll).is_some_and(ListRow::is_sticky_header) {
        1
    } else {
        0
    }
}

fn paint_list_row(
    frame: &mut Frame<'_>,
    surface: Rect,
    hits: &mut QueueHitMap,
    list_row: &ListRow,
    y: u16,
    content_width: u16,
    base_list_interactive: bool,
) {
    match list_row {
        ListRow::Blank => put_line(frame, surface, y, content_width, &Line::from("")),
        ListRow::Header(kind, _section_idx, line) => {
            put_line(frame, surface, y, content_width, line);
            if *kind == SectionKind::Done && base_list_interactive {
                hits.push(QueueHitTarget::Drawer, Rect::new(0, y, content_width, 1));
            }
        }
        ListRow::IndexHeader(line) => {
            put_line(frame, surface, y, content_width, line);
        }
        ListRow::ProjectRow { index, line } => {
            put_line(frame, surface, y, content_width, line);
            if base_list_interactive {
                hits.push(
                    QueueHitTarget::ProjectRow(*index),
                    Rect::new(0, y, content_width, 1),
                );
                hits.push_copyable(Rect::new(0, y, content_width, 1));
            }
        }
        ListRow::ArchivedHeader { line } => {
            put_line(frame, surface, y, content_width, line);
            if base_list_interactive {
                hits.push(
                    QueueHitTarget::ArchivedHeader,
                    Rect::new(0, y, content_width, 1),
                );
            }
        }
        ListRow::InboxHeader { line } => {
            put_line(frame, surface, y, content_width, line);
            if base_list_interactive {
                hits.push(
                    QueueHitTarget::InboxHeader,
                    Rect::new(0, y, content_width, 1),
                );
            }
        }
        ListRow::GroupHeader { id, line } => {
            put_line(frame, surface, y, content_width, line);
            if base_list_interactive {
                hits.push(
                    QueueHitTarget::GroupHeader(*id),
                    Rect::new(0, y, content_width, 1),
                );
            }
        }
        ListRow::Hint(line) => put_line(frame, surface, y, content_width, line),
        ListRow::Task {
            id,
            line,
            identifier,
            content_x,
            content_width: copy_w,
        } => {
            put_line(frame, surface, y, content_width, line);
            if base_list_interactive {
                hits.push(QueueHitTarget::Task(*id), Rect::new(0, y, content_width, 1));
                if let Some((x, width)) = identifier {
                    hits.push(QueueHitTarget::TaskNumber(*id), Rect::new(*x, y, *width, 1));
                }
            }
            hits.push_copyable(Rect::new(*content_x, y, *copy_w, 1));
        }
        ListRow::Detail {
            line,
            content_x,
            content_width: copy_w,
        } => {
            put_line(frame, surface, y, content_width, line);
            hits.push_copyable(Rect::new(*content_x, y, *copy_w, 1));
        }
        ListRow::Unbuilt { .. } => {
            debug_assert!(false, "a list row was painted before it was built");
        }
    }
}

/// Ends the label of a row whose message line `z` hid.
pub const HIDDEN_MESSAGE_MARKER: &str = "✉";

/// The live line's painted rows, in the peek footer's `└─` style and wrapped under itself.
fn live_line_rows(text: &str, row_width: u16) -> Vec<TaskRowLine> {
    let room = live_line_room(row_width);
    crate::ui::edit::wrap_text_lines(text, room)
        .into_iter()
        .enumerate()
        .map(|(index, row)| {
            let prefix = if index == 0 { "    └─ " } else { "       " };
            TaskRowLine {
                line: paint_bounded_line(&format!("{prefix}{}", row), row_width, style_dim()),
                content_x: 7,
                content_width: u16::try_from(display_width(&row))
                    .unwrap_or(u16::MAX)
                    .max(1),
                identifier: None,
            }
        })
        .collect()
}

/// How many rows [`live_line_rows`] paints, without painting them.
fn live_line_row_count(text: &str, row_width: u16) -> usize {
    crate::ui::edit::wrap_text_line_count(text, live_line_room(row_width))
}

fn live_line_room(row_width: u16) -> usize {
    row_width.saturating_sub(9).max(1) as usize
}

/// Read-only accordion body under an expanded task: a block or review's own lines (led by
/// the live line it replaces), or a short notes preview.
///
/// The peek (`→`) shows up to [`PEEK_NOTES_LINE_LIMIT`] wrapped note lines; a dim
/// "… N more lines" tail names whatever did not fit. A final corner closes the gutter,
/// while the full task details remain behind `Enter` on the task page.
const PEEK_NOTES_LINE_LIMIT: usize = 5;

/// Peek accordion gutter (`    │ `). Copyable content starts after these cells.
const PEEK_DETAIL_INDENT: &str = "    │ ";
/// The final corner joins the note gutter back to the task row above.
const PEEK_DETAIL_END: &str = "    └";

fn detail_lines_for_task(
    task: &Task,
    tasks: &[Arc<Task>],
    width: u16,
    now: SystemTime,
) -> Vec<(Line<'static>, u16, u16)> {
    let indent = PEEK_DETAIL_INDENT;
    let content_x = u16::try_from(display_width(indent)).unwrap_or(0);
    let content_width = width.saturating_sub(content_x);
    let mut lines: Vec<(Line<'static>, u16, u16)> = Vec::new();
    let push = |lines: &mut Vec<(Line<'static>, u16, u16)>, line: Line<'static>| {
        lines.push((line, content_x, content_width));
    };
    // A block or review reads first and stands alone: the live line, then its own text. Every
    // other task shows its links, then its notes.
    let room = (width as usize)
        .saturating_sub(display_width(indent) + 1)
        .max(1);
    let block_lines = peek_block_lines(task, tasks, now);
    let has_block = !block_lines.is_empty();
    // Peek text is dim, whatever it says: the row above stays the one thing at full weight.
    for text in block_lines.into_iter().chain(after_peek_lines(task, tasks)) {
        for row in crate::ui::edit::wrap_text_lines(&text, room) {
            push(
                &mut lines,
                paint_bounded_line(&format!("{indent}{}", row), width, style_dim()),
            );
        }
    }
    let notes_text = task.notes.as_deref().map(str::trim).unwrap_or_default();
    if has_block {
        // A block or review peek has no notes: they stay behind `Enter`.
    } else if notes_text.is_empty() {
        push(
            &mut lines,
            paint_bounded_line(&format!("{indent}no notes yet"), width, style_dim()),
        );
    } else {
        // Preview rows wrap at word boundaries like every other note surface, so
        // a long line continues under itself instead of being cut at the edge.
        let room = (width as usize).saturating_sub(display_width(indent) + 1);
        let mut shown = 0usize;
        let mut remaining = 0usize;
        let mut in_fence = false;
        for note_row in crate::ui::edit::wrap_text_lines(notes_text, room) {
            if shown < PEEK_NOTES_LINE_LIMIT {
                let md = crate::ui::markdown::paint_notes_line(
                    &note_row,
                    room,
                    style_plain(),
                    &mut in_fence,
                );
                let mut spans = vec![Span::styled(indent.to_string(), style_dim())];
                spans.extend(md.spans);
                push(&mut lines, crate::ui::markdown::dim_line(Line::from(spans)));
                shown += 1;
            } else {
                remaining += 1;
            }
        }
        if remaining > 0 {
            push(
                &mut lines,
                paint_bounded_line(
                    &format!("{indent}… {remaining} more lines"),
                    width,
                    style_dim(),
                ),
            );
        }
    }
    push(
        &mut lines,
        paint_bounded_line(PEEK_DETAIL_END, width, style_dim()),
    );
    lines
}

/// The inline reply box's list rows, and its caret (row within them, column).
fn row_reply_rows(
    reply: &RowReplyPaint<'_>,
    row_width: u16,
) -> (Vec<ListRow>, Option<(usize, u16)>) {
    const INDENT: &str = "    ";
    let width = row_width as usize;
    let mut rows = Vec::new();
    let labelled = |label: &str, text: &str, style: Style, rows: &mut Vec<ListRow>| {
        let lead = format!("{INDENT}{label}");
        let indent = display_width(&lead);
        let room = width.saturating_sub(indent).max(1);
        for (index, wrapped) in crate::ui::edit::wrap_text_lines(&super::terminal_text(text), room)
            .into_iter()
            .enumerate()
        {
            let head = if index == 0 {
                lead.clone()
            } else {
                " ".repeat(indent)
            };
            rows.push(ListRow::Detail {
                line: paint_bounded_line(&format!("{head}{}", wrapped), row_width, style),
                content_x: u16::try_from(indent).unwrap_or(u16::MAX),
                content_width: u16::try_from(display_width(&wrapped))
                    .unwrap_or(u16::MAX)
                    .max(1),
            });
        }
    };
    for (label, text) in reply.context.into_iter().flatten() {
        labelled(label, text, style_plain(), &mut rows);
    }
    let lead = format!("{INDENT}└ you  ");
    let indent = display_width(&lead);
    let field_width = width.saturating_sub(indent).max(1);
    reply.width.set(field_width);
    let (draft_rows, cursor_row, cursor_col) =
        crate::ui::edit::wrapped_edit_rows(reply.draft, field_width);
    let first = rows.len();
    let empty = reply.draft.value().is_empty();
    for (index, row) in draft_rows.iter().enumerate() {
        let head = if index == 0 {
            lead.clone()
        } else {
            " ".repeat(indent)
        };
        let text = if empty {
            reply.placeholder.to_string()
        } else {
            super::terminal_text(row)
        };
        rows.push(ListRow::Detail {
            line: paint_bounded_line(&format!("{head}{text}"), row_width, style_bold()),
            content_x: u16::try_from(indent).unwrap_or(u16::MAX),
            content_width: u16::try_from(display_width(&text))
                .unwrap_or(u16::MAX)
                .max(1),
        });
    }
    let caret = (
        first + cursor_row,
        u16::try_from(indent + cursor_col).unwrap_or(u16::MAX),
    );
    if let Some(refusal) = reply.refusal {
        labelled("       ", refusal, style_dim(), &mut rows);
    }
    (rows, Some(caret))
}

/// The peek's block or review lines, one per item before wrapping: the live line, then why
/// and `Decide:` the options (or the needs) for a block, the done text and every check on one
/// line for a review. Empty unless the task is blocked or in review with a recorded block.
fn peek_block_lines(task: &Task, tasks: &[Arc<Task>], now: SystemTime) -> Vec<String> {
    let mut lines = Vec::new();
    // A notice peeks its notes, whatever its status: it has no live line to lead with.
    if !matches!(task.status, HumanStatus::Blocked | HumanStatus::Review) || task.is_notice() {
        return lines;
    }
    let one_line = |text: &str| super::terminal_text(&one_line(text));
    // Gate on the record, not the status: a bare blocked or review task (a notice in review,
    // say) peeks as today, notes and all.
    let review = task.status == HumanStatus::Review;
    let Some(block) = task
        .block
        .as_ref()
        .filter(|block| block.is_review() == review)
    else {
        return lines;
    };
    if let Some(live) = live_line(task, tasks, now) {
        lines.push(super::terminal_text(&live));
    }
    if review {
        if let Some(done) = block.done.as_deref() {
            lines.push(one_line(done));
        }
        if !block.checks.is_empty() {
            let checks = block
                .checks
                .iter()
                .map(|check| format!("{} {}", check_glyph(check.state), one_line(&check.text)))
                .collect::<Vec<_>>()
                .join("   ");
            lines.push(checks);
        }
        return lines;
    }
    if let Some(why) = block.why.as_deref() {
        lines.push(one_line(why));
    }
    if !block.options.is_empty() {
        let options = block
            .options
            .iter()
            .map(|option| one_line(option))
            .collect::<Vec<_>>()
            .join(" · ");
        lines.push(format!("Decide: {options}"));
    } else if let Some(needs) = block.needs.as_deref() {
        lines.push(one_line(needs));
    }
    lines
}

/// The list rows, the last row to keep visible (peek or reply box), the selected row, and
/// the reply box's caret (list row, column).
type BuiltListRows = (
    Vec<ListRow>,
    Option<usize>,
    Option<usize>,
    Option<(usize, u16)>,
);

/// Build the deferred task rows that overlap `range`, in place of their placeholders.
#[allow(clippy::too_many_arguments)]
fn build_deferred_rows(
    model: &QueueFrameModel<'_>,
    links: &FrameLinks,
    geo: &TierGeometry,
    rail: bool,
    rows: &mut [ListRow],
    deferred: &[DeferredTask],
    range: std::ops::Range<usize>,
) {
    if deferred.is_empty() || range.is_empty() {
        return;
    }
    let names = crate::scope::ProjectNames::new(model.project_titles);
    let reply_caret = std::cell::Cell::new(None);
    let build = RowBuild {
        model,
        geo,
        rail,
        names: &names,
        // Deferred rows are never peeked and never host the reply box.
        detail_target: None,
        reply_caret: &reply_caret,
        deferred: None,
        links,
    };
    let first = deferred.partition_point(|task| task.start + task.count <= range.start);
    for task in deferred[first..]
        .iter()
        .take_while(|task| task.start < range.end)
    {
        let mut built = Vec::with_capacity(task.count);
        push_task_rows(
            &build, task.id, &mut built, &mut None, &mut None, task.flags,
        );
        debug_assert_eq!(
            built.len(),
            task.count,
            "a counted task row built to a different number of lines"
        );
        for (slot, row) in rows[task.start..].iter_mut().zip(built) {
            *slot = row;
        }
    }
}

#[cfg(test)]
thread_local! {
    /// Tests compare a viewport-only list build against building every row.
    static FULL_LIST_BUILD: std::cell::Cell<bool> = const { std::cell::Cell::new(false) };
}

/// Whether this paint is the reference a test compares against: every list row built up
/// front instead of only the visible ones, and each notes row's code fences counted afresh.
fn full_list_build() -> bool {
    #[cfg(test)]
    {
        FULL_LIST_BUILD.with(std::cell::Cell::get)
    }
    #[cfg(not(test))]
    {
        false
    }
}

/// Run `paint` with every list row built up front, the reference a viewport-only build must
/// match cell for cell.
#[cfg(test)]
pub(crate) fn with_full_list_build<T>(paint: impl FnOnce() -> T) -> T {
    FULL_LIST_BUILD.with(|full| full.set(true));
    let result = paint();
    FULL_LIST_BUILD.with(|full| full.set(false));
    result
}

/// Builds the list rows plus the index of an open accordion detail or selected task, which
/// must stay fully visible in the viewport.
fn build_list_rows(
    model: &QueueFrameModel<'_>,
    links: &FrameLinks,
    geo: &TierGeometry,
    rail: bool,
    deferred: Option<&std::cell::RefCell<Vec<DeferredTask>>>,
) -> BuiltListRows {
    let (mut out, mut anchor, selected, mut caret) =
        build_list_rows_inner(model, links, geo, rail, deferred);
    // A refresh can take the reply box's row off this list (unblocked or finished
    // elsewhere) while the box still owns input: keep the draft painted below the list,
    // under the task's own line, so it never edits out of sight.
    if let Some(reply) = model.row_reply.filter(|_| !rail) {
        let painted = out
            .iter()
            .any(|row| matches!(row, ListRow::Task { id, .. } if *id == reply.task));
        if !painted {
            out.push(ListRow::Blank);
            if let Some(task) = model.tasks.iter().find(|task| task.id == reply.task) {
                let label = format!(
                    "  {} {}  · not on this list",
                    task.board_identifier().unwrap_or_default(),
                    super::terminal_text(&task.title.replace(['\n', '\r'], " "))
                );
                out.push(ListRow::Detail {
                    line: paint_bounded_line(&label, geo.row_width, style_dim()),
                    content_x: 2,
                    content_width: u16::try_from(display_width(&label))
                        .unwrap_or(u16::MAX)
                        .max(1),
                });
            }
            let (rows, row_caret) = row_reply_rows(&reply, geo.row_width);
            let first = out.len();
            out.extend(rows);
            if let Some((row, column)) = row_caret.filter(|_| reply.caret) {
                caret = Some((first + row, column));
            }
            anchor = Some(out.len() - 1);
        }
    }
    (out, anchor, selected, caret)
}

/// The per-row flags a list section passes down to its task rows.
#[derive(Debug, Clone, Copy)]
struct RowFlags {
    thread_label: bool,
    dim: bool,
    project_label: bool,
    in_group: bool,
}

/// A task whose rows were counted but not built, so the painter builds only the ones it shows.
#[derive(Debug, Clone, Copy)]
struct DeferredTask {
    start: usize,
    count: usize,
    id: Uuid,
    flags: RowFlags,
}

/// What every task row of one list build shares.
struct RowBuild<'m, 'a> {
    model: &'m QueueFrameModel<'a>,
    geo: &'m TierGeometry,
    rail: bool,
    names: &'m crate::scope::ProjectNames<'a>,
    detail_target: Option<Uuid>,
    reply_caret: &'m std::cell::Cell<Option<(usize, u16)>>,
    /// When set, rows that are not peeked or replying are counted and deferred here.
    deferred: Option<&'m std::cell::RefCell<Vec<DeferredTask>>>,
    links: &'m FrameLinks,
}

/// Push one task's rows: its wrapped title and label, its live line, and an open reply box or
/// peek under it.
fn push_task_rows(
    build: &RowBuild<'_, '_>,
    id: Uuid,
    out: &mut Vec<ListRow>,
    selected_idx: &mut Option<usize>,
    anchor_last_idx: &mut Option<usize>,
    flags: RowFlags,
) {
    let RowBuild {
        model,
        geo,
        rail,
        names,
        detail_target,
        reply_caret,
        ..
    } = *build;
    let RowFlags {
        thread_label,
        dim,
        project_label,
        in_group,
    } = flags;
    let Some(task) = build.links.task(model.tasks, id) else {
        // Stale ids may outlive a snapshot refresh. Skip them without inventing a row.
        return;
    };
    // The row's `#thread · project` label, painted after the title or, when the row
    // is peeked, on the peek's closing line instead, so it never paints twice. That
    // closing line also names the assignee (unless the filter, the `@name` View, or an
    // assignee sub-header already says it) and the base.
    let meta = row_label(
        task,
        model.thread_labels && thread_label,
        project_label,
        names,
    );
    let assignee_label =
        model.assignee_labels && !(in_group && model.view.group == GroupBy::Assignee);
    // The peek's closing line; only the peeked row paints one.
    let peek_meta = if detail_target == Some(task.id) {
        fit_row_meta(
            task.assignee
                .as_deref()
                .filter(|_| assignee_label)
                .map(assignee_handle),
            task.base.as_deref().map(|name| format!("⎇ {name}")),
            None,
            Some(meta.clone()),
        )
    } else {
        String::new()
    };
    let selected = model.selection_id == Some(task.id)
        && !matches!(
            model.overlay,
            QueueOverlay::ScopeDropdown { .. } | QueueOverlay::AfterPicker(_)
        );
    let marked = model.marked_ids.contains(&task.id);
    // A long title wraps onto continuation lines indented under its own first
    // row; every painted line carries the task's hit target and selection.
    let identifier = task.board_identifier();
    // The live line belongs to its row: every wrapped line is a task line, so a click on
    // it acts on the task and selection follow keeps it in view. The peek replaces it.
    let live_text = (!rail && detail_target != Some(task.id))
        .then(|| row_live_line(task, model.tasks, model.now))
        .flatten();
    // `z` drops the line and leaves a marker in the label, so a waiting message still
    // shows. The rail paints no line either way, so it marks the same rows.
    let hidden_message = model.messages_hidden
        && detail_target != Some(task.id)
        && (live_text.is_some() || (rail && row_live_line(task, model.tasks, model.now).is_some()));
    let live_text = live_text.filter(|_| !model.messages_hidden);
    // Where the row stands in a chain (`waiting on @pi`, `after T202`, `before T5`) leads
    // its label, then step progress; the peek says it in its own lines, so the peek's
    // footer keeps the plain label.
    let row_meta = fit_row_meta(
        None,
        row_wait_label_linked(task, model.tasks, || build.links.before(task)),
        row_step_label(task),
        Some(meta.clone()),
    );
    let row_meta = if hidden_message {
        fit_row_meta(
            None,
            None,
            Some(row_meta),
            Some(HIDDEN_MESSAGE_MARKER.to_string()),
        )
    } else {
        row_meta
    };
    let label =
        (detail_target != Some(task.id) && !row_meta.is_empty()).then_some(row_meta.as_str());
    // Out of the viewport for now: count the rows the task takes and leave placeholders;
    // the painter builds the styled lines only for the rows it shows.
    let deferrable = detail_target != Some(task.id)
        && !model
            .row_reply
            .is_some_and(|reply| reply.task == task.id && !rail);
    if let Some(deferred) = build.deferred.filter(|_| deferrable) {
        let glyph = task_status_glyph(task, model.tasks);
        let title_rows = if rail {
            rail_row_layout(
                &task.title,
                glyph,
                identifier.as_deref(),
                selected,
                marked,
                geo.row_width,
                0,
                label,
            )
            .row_count()
        } else {
            labelled_row_layout(
                task_row_cells(glyph, identifier.as_deref(), geo, 0),
                &task.title,
                label,
            )
            .row_count()
        };
        let live_rows = live_text.as_deref().map_or(0, |text| {
            live_line_row_count(&super::terminal_text(text), geo.row_width)
        });
        let count = title_rows + live_rows;
        let start = out.len();
        out.extend((0..count).map(|_| ListRow::Unbuilt { id: task.id }));
        if selected {
            *selected_idx = Some(out.len() - 1);
        }
        deferred.borrow_mut().push(DeferredTask {
            start,
            count,
            id: task.id,
            flags,
        });
        return;
    }
    let lines = if rail {
        paint_rail_row_lines(
            task,
            task_status_glyph(task, model.tasks),
            identifier.as_deref(),
            selected,
            marked,
            geo.row_width,
            0,
            label,
        )
    } else {
        paint_labelled_task_row_lines(
            &TaskRowPaint {
                glyph: task_status_glyph(task, model.tasks),
                identifier: identifier.as_deref(),
                title: &task.title,
                selected,
                marked,
                title_bold: false,
                // AC-41: every row of a read-only archived focus paints dim.
                dim: dim || model.rows_dim,
            },
            geo,
            0,
            // Whatever hangs under the row at the `└` column, its live line or its open
            // peek, joins the wrapped title through the gutter.
            live_text.is_some() || detail_target == Some(task.id),
            label,
        )
    };
    let live = live_text
        .map(|text| live_line_rows(&super::terminal_text(&text), geo.row_width))
        .unwrap_or_default();
    if selected {
        *selected_idx = Some(out.len());
    }
    for painted in lines.into_iter().chain(live) {
        out.push(ListRow::Task {
            id: task.id,
            line: painted.line,
            identifier: painted.identifier,
            content_x: painted.content_x,
            content_width: painted.content_width,
        });
    }
    if selected {
        // Selection follow anchors the whole block, so wrapped title and metadata lines
        // never leave the selected task's tail below the fold.
        *selected_idx = Some(out.len() - 1);
    }
    if let Some(reply) = model
        .row_reply
        .filter(|reply| reply.task == task.id && !rail)
    {
        let (rows, caret) = row_reply_rows(&reply, geo.row_width);
        let first = out.len();
        out.extend(rows);
        if let Some((row, column)) = caret.filter(|_| reply.caret) {
            reply_caret.set(Some((first + row, column)));
        }
        *anchor_last_idx = Some(out.len() - 1);
    }
    if detail_target == Some(task.id) {
        let mut details = detail_lines_for_task(task, model.tasks, geo.row_width, model.now);
        if !peek_meta.is_empty() {
            details.pop();
        }
        for (line, content_x, content_width) in details {
            out.push(ListRow::Detail {
                line,
                content_x,
                content_width,
            });
        }
        *anchor_last_idx = Some(out.len() - 1);
    }
    if detail_target == Some(task.id) && !peek_meta.is_empty() {
        let room = geo.row_width.saturating_sub(9).max(1) as usize;
        for (index, row) in crate::ui::edit::wrap_text_lines(&peek_meta, room)
            .into_iter()
            .enumerate()
        {
            let prefix = if index == 0 { "    └─ " } else { "       " };
            out.push(ListRow::Detail {
                line: Line::from(Span::styled(format!("{prefix}{}", row), style_dim())),
                content_x: 7,
                content_width: display_width(&row) as u16,
            });
        }
        *anchor_last_idx = Some(out.len() - 1);
    }
}

fn build_list_rows_inner(
    model: &QueueFrameModel<'_>,
    links: &FrameLinks,
    geo: &TierGeometry,
    rail: bool,
    deferred: Option<&std::cell::RefCell<Vec<DeferredTask>>>,
) -> BuiltListRows {
    let mut out = Vec::new();
    let mut anchor_last_idx: Option<usize> = None;
    let mut selected_idx: Option<usize> = None;
    let reply_caret: std::cell::Cell<Option<(usize, u16)>> = std::cell::Cell::new(None);
    // One name lookup for the whole list, so a titled board resolves each path once.
    let names = crate::scope::ProjectNames::new(model.project_titles);
    // Every section heading has one blank list row above it. This row remains ordinary list
    // content, so selection scrolling keeps the section and its first task reachable.
    out.push(ListRow::Blank);

    // The peek weaves inline under its row in BOTH tiers: rows keep their tier styling,
    // the peek body is ordinary list content that scrolls with the section. The rail has
    // no peek: the task column already shows the task.
    let detail_target = if matches!(model.overlay, QueueOverlay::None) && !rail {
        model.detail_open
    } else {
        None
    };

    let build = RowBuild {
        model,
        geo,
        rail,
        names: &names,
        detail_target,
        reply_caret: &reply_caret,
        deferred,
        links,
    };
    let push_task = |id: Uuid,
                     out: &mut Vec<ListRow>,
                     selected_idx: &mut Option<usize>,
                     anchor_last_idx: &mut Option<usize>,
                     thread_label: bool,
                     dim: bool,
                     project_label: bool,
                     in_group: bool| {
        push_task_rows(
            &build,
            id,
            out,
            selected_idx,
            anchor_last_idx,
            RowFlags {
                thread_label,
                dim,
                project_label,
                in_group,
            },
        );
    };
    // A grouped section's (or the inbox's) sub-headers, each followed by its rows unless
    // folded.
    let push_groups = |section: &QueueSection,
                       out: &mut Vec<ListRow>,
                       selected_idx: &mut Option<usize>,
                       anchor_last_idx: &mut Option<usize>,
                       thread_label: bool,
                       project_label: bool| {
        for group in &section.groups {
            let folded = model.folded_groups.contains(&group.header_id);
            let header_selected = model.selection_id == Some(group.header_id);
            out.push(ListRow::GroupHeader {
                id: group.header_id,
                line: paint_group_header(
                    &group.label,
                    group.task_ids.len(),
                    geo.row_width,
                    header_selected,
                    folded,
                    true,
                ),
            });
            if header_selected {
                *selected_idx = Some(out.len() - 1);
            }
            if folded {
                continue;
            }
            for id in group.task_ids.iter().copied() {
                push_task(
                    id,
                    out,
                    selected_idx,
                    anchor_last_idx,
                    thread_label,
                    false,
                    project_label,
                    true,
                );
            }
        }
    };

    // The projects index paints navigation rows, not task sections. It is the one
    // surface whose rows are neither tasks nor chrome.
    if model.projects_index {
        out.push(ListRow::IndexHeader(paint_index_header(geo.row_width)));
        out.push(ListRow::Blank);
        if model.projects.is_empty() {
            out.push(ListRow::Hint(paint_bounded_line(
                "    no projects match",
                geo.row_width,
                style_dim(),
            )));
            return (out, anchor_last_idx, selected_idx, reply_caret.get());
        }
        for (index, _row) in model.projects.iter().enumerate() {
            let selected = index == model.projects_cursor;
            let (line, caret) = paint_project_row(model, &names, index, selected, geo.row_width);
            out.push(ListRow::ProjectRow { index, line });
            if selected {
                selected_idx = Some(out.len() - 1);
                if let Some(column) = caret {
                    reply_caret.set(Some((out.len() - 1, column)));
                }
            }
        }
        return (out, anchor_last_idx, selected_idx, reply_caret.get());
    }

    if model.view.sections.is_empty() && !model.search_query.trim().is_empty() {
        let message = format!("    no tasks match \"{}\"", model.search_query.trim());
        out.push(ListRow::Hint(paint_bounded_line(
            &message,
            geo.row_width,
            style_dim(),
        )));
        return (out, anchor_last_idx, selected_idx, reply_caret.get());
    }

    if let Some(summary) = model.summary.as_deref() {
        out.push(ListRow::Hint(paint_bounded_line(
            &format!("    {summary}"),
            geo.row_width,
            style_dim(),
        )));
    }

    for (section_idx, section) in model.view.sections.iter().enumerate() {
        // Inbox and archived paint their own selectable headers, dim rows under them.
        if section.kind == SectionKind::Archived {
            out.push(ListRow::Blank);
            out.push(ListRow::ArchivedHeader {
                line: paint_group_header(
                    "archived",
                    section.count,
                    geo.row_width,
                    model.archived_header_selected,
                    model.archived_collapsed,
                    true,
                ),
            });
            // The header pin must drive viewport follow exactly like a task row.
            if model.archived_header_selected {
                selected_idx = Some(out.len() - 1);
            }
            out.push(ListRow::Blank);
            if model.archived_collapsed {
                continue;
            }
            for id in section.task_ids.iter().copied() {
                // Archived rows paint dim but carry the same label as drawer rows.
                push_task(
                    id,
                    &mut out,
                    &mut selected_idx,
                    &mut anchor_last_idx,
                    true,
                    true,
                    model.show_project_meta,
                    false,
                );
            }
            continue;
        }
        if section.kind == SectionKind::Inbox {
            if !matches!(out.last(), Some(&ListRow::Blank)) {
                out.push(ListRow::Blank);
            }
            out.push(ListRow::InboxHeader {
                line: paint_group_header(
                    "inbox",
                    section.count,
                    geo.row_width,
                    model.inbox_header_selected,
                    model.inbox_collapsed,
                    false,
                ),
            });
            if model.inbox_header_selected {
                selected_idx = Some(out.len() - 1);
            }
            if model.inbox_collapsed {
                continue;
            }
            let grouped = !section.groups.is_empty();
            let thread_label =
                model.thread_labels && !(grouped && model.view.group == GroupBy::Thread);
            // Every desk inbox row is a desk task; its section already says so.
            let inbox_project_label = model.show_project_meta
                && model.surface != BoardSurface::Desk
                && !(grouped && model.view.group == GroupBy::Project);
            if grouped {
                push_groups(
                    section,
                    &mut out,
                    &mut selected_idx,
                    &mut anchor_last_idx,
                    thread_label,
                    inbox_project_label,
                );
                continue;
            }
            for id in section.task_ids.iter().copied() {
                push_task(
                    id,
                    &mut out,
                    &mut selected_idx,
                    &mut anchor_last_idx,
                    thread_label,
                    false,
                    inbox_project_label,
                    false,
                );
            }
            continue;
        }
        if !matches!(out.last(), Some(&ListRow::Blank)) {
            out.push(ListRow::Blank);
        }

        out.push(ListRow::Header(
            section.kind,
            section_idx,
            paint_section_header(section, geo.row_width, model.surface),
        ));
        out.push(ListRow::Blank);
        if section.empty_hint {
            out.push(ListRow::Hint(paint_empty_hint(geo.row_width)));
            continue;
        }
        // Row labels omit whatever the surface, its filter, or its grouping already says
        // (the frame model's two dimension flags).
        // A section that actually groups drops its grouped dimension; ungrouped sections
        // (the done drawer) keep it.
        let grouped = !section.groups.is_empty();
        let thread_label = model.thread_labels && !(grouped && model.view.group == GroupBy::Thread);
        // `ON DECK · desk` already names its rows' scope.
        let section_project_label = model.show_project_meta
            && !(grouped && model.view.group == GroupBy::Project)
            && !(model.surface == BoardSurface::Desk && section.kind == SectionKind::OnDeck);
        if grouped {
            push_groups(
                section,
                &mut out,
                &mut selected_idx,
                &mut anchor_last_idx,
                thread_label,
                section_project_label,
            );
            continue;
        }
        for id in section.task_ids.iter().copied() {
            push_task(
                id,
                &mut out,
                &mut selected_idx,
                &mut anchor_last_idx,
                thread_label,
                false,
                section_project_label,
                false,
            );
        }
    }
    (out, anchor_last_idx, selected_idx, reply_caret.get())
}

/// Column geometry of the projects index. The four count columns are anchored to the
/// right edge, so the name column absorbs whatever width the frame has instead of
/// truncating at a fixed cell. A THREADS column opens between name and counts once the
/// frame is wide enough to give both a fair share.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) struct IndexColumns {
    /// First cell of the name (after the ` ▸ ` marker).
    pub name_x: usize,
    /// Cells available to the name cell (basename, path disambiguation, `here`).
    pub name_w: usize,
    /// Threads column `(x, width)` when the frame paints one.
    pub threads: Option<(usize, usize)>,
    /// Exclusive right edge of NEEDS YOU.
    pub needs_end: usize,
    /// Exclusive right edge of IN MOTION.
    pub motion_end: usize,
    /// Exclusive right edge of ON DECK.
    pub on_deck_end: usize,
    /// Exclusive right edge of DONE, or the compact overflow marker when DONE is hidden.
    pub done_end: usize,
    /// Whether the DONE count lane is present (the narrow preview rail shows `…` instead).
    pub done_visible: bool,
    /// Column legend words, shortened where four full labels would crowd the name.
    pub labels: (&'static str, &'static str, &'static str, &'static str),
}

/// Cells taken by the ` ▸ ` / `   ` row marker.
const INDEX_NAME_X: usize = 3;
/// Gap between adjacent index columns.
const INDEX_GAP: usize = 2;
/// Narrowest frame that paints the THREADS column.
pub(crate) const INDEX_THREADS_MIN_WIDTH: usize = 100;
/// The name column's existing 24-cell floor needs short labels through 65 cells: four
/// full labels, their gaps, and the right margin first fit beside it at 66.
const INDEX_FULL_LABELS_MIN_WIDTH: usize = 66;

pub(crate) fn index_columns(width: usize) -> IndexColumns {
    let compact = width < INDEX_FULL_LABELS_MIN_WIDTH;
    // The 32-cell preview rail cannot carry four count lanes beside a readable PROJECT
    // heading. Hide DONE there behind an overflow marker; 50-column full boards are unchanged.
    let done_visible = width >= 34;
    let labels = if !done_visible {
        ("NEED", "MOTION", "DECK", "…")
    } else if compact {
        ("NEED", "MOTION", "DECK", "DONE")
    } else {
        ("NEEDS YOU", "IN MOTION", "ON DECK", "DONE")
    };
    // One-cell compact gaps preserve the old 24-cell name floor at 50 columns.
    let gap = if compact { 1 } else { INDEX_GAP };
    let done_end = width.saturating_sub(gap);
    let on_deck_end = done_end.saturating_sub(labels.3.len() + gap);
    let motion_end = on_deck_end.saturating_sub(labels.2.len() + gap);
    let needs_end = motion_end.saturating_sub(labels.1.len() + gap);
    let needs_start = needs_end.saturating_sub(labels.0.len());
    let available = needs_start.saturating_sub(gap).saturating_sub(INDEX_NAME_X);
    let threads = (width >= INDEX_THREADS_MIN_WIDTH).then(|| {
        // Name keeps two fifths of the shared span, threads the rest.
        let name_w = (available * 2 / 5).max(24);
        let threads_x = INDEX_NAME_X + name_w + INDEX_GAP;
        let threads_w = needs_start
            .saturating_sub(INDEX_GAP)
            .saturating_sub(threads_x);
        (name_w, threads_x, threads_w)
    });
    IndexColumns {
        name_x: INDEX_NAME_X,
        name_w: threads.map_or(available.max(1), |(name_w, _, _)| name_w),
        threads: threads.map(|(_, x, w)| (x, w)),
        needs_end,
        motion_end,
        on_deck_end,
        done_end,
        done_visible,
        labels,
    }
}

/// Pad `spans` from `*x` to `target`, then push `text` there and advance `*x`.
fn place_span(
    spans: &mut Vec<Span<'static>>,
    x: &mut usize,
    target: usize,
    text: String,
    style: Style,
) {
    if target > *x {
        spans.push(Span::raw(" ".repeat(target - *x)));
        *x = target;
    }
    *x += display_width(&text);
    spans.push(Span::styled(text, style));
}

/// Push `text` so that it ends at `end` (right-aligned), advancing `*x`.
fn place_right(
    spans: &mut Vec<Span<'static>>,
    x: &mut usize,
    end: usize,
    text: String,
    style: Style,
) {
    let start = end.saturating_sub(display_width(&text));
    place_span(spans, x, start, text, style);
}

/// The projects index's dim column legend: names left, counts right-aligned over
/// their numbers.
fn paint_index_header(width: u16) -> Line<'static> {
    let columns = index_columns(width as usize);
    let mut spans = Vec::new();
    let mut x = 0;
    place_span(
        &mut spans,
        &mut x,
        columns.name_x,
        "PROJECT".to_string(),
        style_dim(),
    );
    if let Some((threads_x, threads_w)) = columns.threads {
        if threads_w >= "THREADS".len() {
            place_span(
                &mut spans,
                &mut x,
                threads_x,
                "THREADS".to_string(),
                style_dim(),
            );
        }
    }
    for (end, label) in [
        (columns.needs_end, columns.labels.0),
        (columns.motion_end, columns.labels.1),
        (columns.on_deck_end, columns.labels.2),
        (columns.done_end, columns.labels.3),
    ] {
        place_right(&mut spans, &mut x, end, label.to_string(), style_dim());
    }
    bound_line(Line::from(spans), width as usize)
}

/// A count cell: zero paints a dim `·` so the eye skips it; a live number takes the
/// weight of its lane (NEEDS YOU bold, IN MOTION plain, ON DECK and DONE dim).
fn index_count(value: usize, live_style: Style) -> (String, Style) {
    if value == 0 {
        ("\u{b7}".to_string(), style_dim())
    } else {
        (value.to_string(), live_style)
    }
}

/// `#a #b #c  +n`: as many thread names as fit, then a dim overflow count.
pub(crate) fn threads_cell(threads: &[String], width: usize) -> String {
    if threads.is_empty() || width == 0 {
        return String::new();
    }
    let mut out = String::new();
    let mut shown = 0;
    for (index, thread) in threads.iter().enumerate() {
        let label = format!("#{thread}");
        let remaining = threads.len() - index - 1;
        let overflow = if remaining > 0 {
            format!("  +{remaining}")
        } else {
            String::new()
        };
        let candidate = if out.is_empty() {
            label.clone()
        } else {
            format!("{out} {label}")
        };
        // Reserve room for the overflow marker unless this is the last thread.
        if display_width(&candidate) + display_width(&overflow) > width {
            break;
        }
        out = candidate;
        shown += 1;
    }
    let hidden = threads.len() - shown;
    if shown == 0 {
        return present_line(&format!("+{}", threads.len()), width);
    }
    if hidden > 0 {
        out.push_str(&format!("  +{hidden}"));
    }
    // Thread names are normalized on entry, but the store is hand-editable: escape
    // before painting like every other stored string.
    present_line(&out, width)
}

/// One projects index row: the name cell (basename, a dim `here` on the invocation
/// project), the wide-width thread column, and the right-aligned open-work counts.
fn paint_project_row(
    model: &QueueFrameModel<'_>,
    names: &crate::scope::ProjectNames<'_>,
    index: usize,
    selected: bool,
    width: u16,
) -> (Line<'static>, Option<u16>) {
    let Some(row) = model.projects.get(index) else {
        return (paint_bounded_line("", width, style_plain()), None);
    };
    let columns = index_columns(width as usize);
    let marker = if selected { "\u{25b8} " } else { "  " };
    let basename = crate::ui::board::project_option_label(Path::new(&row.path), names);
    let name_style = if selected {
        style_bold()
    } else {
        style_plain()
    };
    let here = if row.current {
        " \u{b7} here".to_string()
    } else {
        String::new()
    };
    // The name cell is the basename plus a dim `here` on the launch project. The
    // basename wins over the marker; only when nothing else remains does it truncate.
    // Same-named projects are told apart by the status row, which paints the
    // selected row's full path.
    let name_w = columns.name_w;
    // The cursor row under the title editor paints the draft, windowed round its cursor.
    let editing = model.project_title_edit.filter(|_| selected);
    let mut caret = None;
    let (name, suffix) = if let Some((draft, cursor)) = editing {
        let buffer = crate::ui::edit::EditBuffer::new(draft, cursor);
        let (window, column) = crate::ui::edit::escaped_line_window(&buffer, name_w.max(1));
        caret = Some((columns.name_x as u16).saturating_add(column));
        (window, String::new())
    } else {
        [here, String::new()]
            .iter()
            .find_map(|suffix| {
                let safe_suffix = present_line(suffix, name_w);
                (display_width(&basename) + display_width(&safe_suffix) <= name_w)
                    .then(|| (basename.clone(), safe_suffix))
            })
            .unwrap_or_else(|| (present_line(&basename, name_w.max(1)), String::new()))
    };

    let mut spans = vec![Span::styled(format!(" {marker}"), name_style)];
    let mut x = display_width(&format!(" {marker}"));
    place_span(&mut spans, &mut x, columns.name_x, name, name_style);
    if !suffix.is_empty() {
        let at = x;
        place_span(&mut spans, &mut x, at, suffix, style_dim());
    }
    if let Some((threads_x, threads_w)) = columns.threads {
        let cell = threads_cell(&row.threads, threads_w);
        if !cell.is_empty() {
            place_span(&mut spans, &mut x, threads_x, cell, style_dim());
        }
    }
    let mut counts = vec![
        (columns.needs_end, index_count(row.needs_you, style_bold())),
        (
            columns.motion_end,
            index_count(row.in_motion, style_plain()),
        ),
        (columns.on_deck_end, index_count(row.on_deck, style_dim())),
    ];
    if columns.done_visible {
        counts.push((columns.done_end, index_count(row.done, style_dim())));
    }
    for (end, (text, style)) in counts {
        place_right(&mut spans, &mut x, end, text, style);
    }
    (bound_line(Line::from(spans), width as usize), caret)
}

#[allow(clippy::too_many_arguments)]
fn paint_rail_row_lines(
    task: &Task,
    glyph: &str,
    identifier: Option<&str>,
    selected: bool,
    marked: bool,
    row_width: u16,
    leading_indent: usize,
    label: Option<&str>,
) -> Vec<TaskRowLine> {
    let row_w = row_width as usize;
    let RailRowLayout {
        prefix,
        prefix_cells,
        identifier_width,
        identifier_gap,
        continuation_indent,
        layout,
    } = rail_row_layout(
        &task.title,
        glyph,
        identifier,
        selected,
        marked,
        row_width,
        leading_indent,
        label,
    );
    let segments = &layout.segments;
    let mut lines = Vec::with_capacity(segments.len());
    let mut spans = vec![Span::styled(prefix, style_dim())];
    if let Some(identifier) = identifier {
        spans.push(Span::styled(identifier.to_string(), style_dim()));
        spans.push(Span::styled(" ".to_string(), style_dim()));
    }
    let head = segments
        .first()
        .map(|head| head.to_string())
        .unwrap_or_default();
    let head_cells = display_width(&head);
    spans.push(Span::styled(head, style_dim()));
    lines.push(TaskRowLine {
        line: bound_line(Line::from(spans), row_w),
        content_x: u16::try_from(prefix_cells).unwrap_or(u16::MAX),
        content_width: u16::try_from(identifier_width + identifier_gap + head_cells)
            .unwrap_or(u16::MAX)
            .max(1),
        identifier: identifier.map(|_| {
            (
                u16::try_from(prefix_cells).unwrap_or(u16::MAX),
                u16::try_from(identifier_width).unwrap_or(u16::MAX),
            )
        }),
    });
    for segment in segments.iter().skip(1) {
        let cells = display_width(segment);
        lines.push(TaskRowLine {
            line: bound_line(
                Line::from(Span::styled(
                    format!("{}{segment}", " ".repeat(continuation_indent)),
                    style_dim(),
                )),
                row_w,
            ),
            content_x: u16::try_from(continuation_indent).unwrap_or(u16::MAX),
            content_width: u16::try_from(cells).unwrap_or(u16::MAX).max(1),
            identifier: None,
        });
    }
    // The row label flows after the title exactly as on a full-width row.
    let Some(label) = layout.label.as_deref() else {
        return lines;
    };
    if layout.label_fits {
        if let Some(last) = lines.last_mut() {
            let mut spans = last.line.spans.clone();
            spans.push(Span::styled(format!("  {label}"), style_dim()));
            last.line = bound_line(Line::from(spans), row_w);
        }
        return lines;
    }
    for part in crate::ui::edit::wrap_text_lines(label, layout.room) {
        let cells = display_width(&part);
        lines.push(TaskRowLine {
            line: bound_line(
                Line::from(Span::styled(
                    format!("{}{}", " ".repeat(continuation_indent), part),
                    style_dim(),
                )),
                row_w,
            ),
            content_x: u16::try_from(continuation_indent).unwrap_or(u16::MAX),
            content_width: u16::try_from(cells).unwrap_or(u16::MAX).max(1),
            identifier: None,
        });
    }
    lines
}

/// A rail row's prefix and wrapped title. The title and its label wrap in the narrower of the
/// head and continuation rooms.
struct RailRowLayout<'t> {
    prefix: String,
    prefix_cells: usize,
    identifier_width: usize,
    identifier_gap: usize,
    continuation_indent: usize,
    layout: RowLayout<'t>,
}

impl RailRowLayout<'_> {
    fn row_count(&self) -> usize {
        self.layout.row_count()
    }
}

#[allow(clippy::too_many_arguments)]
fn rail_row_layout<'t>(
    title: &'t str,
    glyph: &str,
    identifier: Option<&str>,
    selected: bool,
    marked: bool,
    row_width: u16,
    leading_indent: usize,
    label: Option<&str>,
) -> RailRowLayout<'t> {
    let row_w = row_width as usize;
    let marker = match (selected, marked) {
        (true, true) => "▸▪",
        (true, false) => "▸ ",
        (false, true) => "▪ ",
        (false, false) => "  ",
    };
    let prefix = format!("{}{marker}{glyph} ", " ".repeat(leading_indent));
    let identifier_width = identifier.map(display_width).unwrap_or(0);
    let identifier_gap = usize::from(identifier_width > 0);
    let prefix_cells = display_width(&prefix);
    let title_x = prefix_cells + identifier_width + identifier_gap;
    let room = row_w.saturating_sub(1).saturating_sub(title_x).max(1);
    let continuation_indent = leading_indent + 4;
    let continuation_room = row_w
        .saturating_sub(1)
        .saturating_sub(continuation_indent)
        .max(1);
    let wrap_room = room.min(continuation_room);
    let segments = crate::ui::edit::wrap_text_lines(title, wrap_room);
    let label = label
        .map(|label| present_line(label, usize::MAX))
        .filter(|label| !label.is_empty());
    let last_w = segments.last().map(|text| display_width(text)).unwrap_or(0);
    let label_fits = label
        .as_deref()
        .is_some_and(|label| last_w + 2 + display_width(label) <= wrap_room);
    RailRowLayout {
        prefix,
        prefix_cells,
        identifier_width,
        identifier_gap,
        continuation_indent,
        layout: RowLayout {
            segments,
            label,
            label_fits,
            room: wrap_room,
        },
    }
}

/// Paint one scoped ON DECK thread block label. Headers are presentation-only: their
/// associated ids stay in the task-only queue stream, so neither keyboard selection nor
/// mouse hit testing can land on this row.
/// A collapsible group header: `{chevron} {word} · {n}` with no rule. Selected,
/// the word is bold and the rest dim; unselected, everything is dim. Never reverse.
fn paint_group_header(
    word: &str,
    count: usize,
    width: u16,
    selected: bool,
    collapsed: bool,
    dim: bool,
) -> Line<'static> {
    let word_style = if selected {
        style_bold()
    } else if dim {
        style_dim()
    } else {
        style_plain()
    };
    let rest_style = if dim { style_dim() } else { style_plain() };
    let chevron = if collapsed { "\u{25b8}" } else { "\u{25be}" };
    bound_line(
        Line::from(vec![
            Span::styled(format!(" {chevron} "), rest_style),
            Span::styled(word.to_string(), word_style),
            Span::styled(format!(" \u{b7} {count}"), rest_style),
        ]),
        width as usize,
    )
}

fn paint_section_header(
    section: &QueueSection,
    width: u16,
    surface: BoardSurface,
) -> Line<'static> {
    let title = section_title(section, surface);
    let left = present_line(&format!(" {title} "), width as usize);
    let right_budget = (width as usize).saturating_sub(display_width(&left));
    let right = if right_budget == 0 {
        String::new()
    } else {
        present_line(&format!("{} ", section.count), right_budget)
    };
    let rule_w = (width as usize)
        .saturating_sub(display_width(&left))
        .saturating_sub(display_width(&right));
    let rule = "\u{2500}".repeat(rule_w);
    bound_line(
        Line::from(vec![
            Span::styled(left, style_bold()),
            Span::styled(rule, style_dim()),
            Span::styled(right, style_dim()),
        ]),
        width as usize,
    )
}

fn section_title(section: &QueueSection, surface: BoardSurface) -> String {
    match section.kind {
        SectionKind::NeedsYou => "NEEDS YOU".to_string(),
        SectionKind::InMotion => "IN MOTION".to_string(),
        SectionKind::Done => "DONE".to_string(),
        SectionKind::Archived => "archived".to_string(),
        SectionKind::Inbox => "inbox".to_string(),
        SectionKind::OnDeck if surface == BoardSurface::Desk && section.project_label.is_none() => {
            "ON DECK \u{b7} desk".to_string()
        }
        SectionKind::OnDeck => "ON DECK".to_string(),
    }
}

fn paint_empty_hint(width: u16) -> Line<'static> {
    // " no open tasks here — p choose project or + add task"
    let spans = vec![
        Span::styled("    no open tasks here — ".to_string(), style_dim()),
        Span::styled("p".to_string(), style_bold()),
        Span::styled(" choose project or ".to_string(), style_dim()),
        Span::styled("+".to_string(), style_bold()),
        Span::styled(" add task".to_string(), style_dim()),
    ];
    bound_line(Line::from(spans), width as usize)
}

fn paint_rule_row(width: u16) -> Line<'static> {
    let rule = "─".repeat(width as usize);
    Line::from(Span::styled(rule, style_dim()))
}

/// An input's placeholder in `width` cells. Its ` · `-separated hints (quick-add's
/// `!p project · !t thread …`) leave whole from the right, never cut, as footer entries do.
fn fit_placeholder(placeholder: &str, width: usize) -> String {
    let parts: Vec<&str> = placeholder.split(VERB_SEPARATOR).collect();
    (1..=parts.len())
        .rev()
        .map(|count| parts[..count].join(VERB_SEPARATOR))
        .find(|shown| display_width(shown) <= width)
        .unwrap_or_else(|| present_line(parts[0], width))
}

/// Paint a shared bottom input: a bold prompt glyph, mono body, dim placeholder
/// while empty, and an optional refusal tail. The caller supplies already-windowed
/// text at `width - 2` cells, exactly matching the cursor budget below.
pub(crate) fn paint_bottom_input_slot(
    frame: &mut Frame<'_>,
    surface: Rect,
    row: u16,
    width: u16,
    input: &BottomInputSlot<'_>,
) {
    // Wrapped continuation rows stack upward from the input line, inside the
    // reserved blank rows; anything past the frame top is dropped rather than
    // overwriting chrome above them.
    let above_count = input.above_rows.len() as u16;
    for (index, above) in input.above_rows.iter().enumerate() {
        let offset = above_count - index as u16;
        let Some(y) = row.checked_sub(offset) else {
            break;
        };
        if y == 0 && offset > 0 {
            break;
        }
        put_line(
            frame,
            surface,
            y,
            width,
            &bound_line(
                Line::from(Span::styled(format!("\u{258e} {above}"), style_bold())),
                width as usize,
            ),
        );
    }
    let body = &input.text;
    let placeholder = input.placeholder;
    let cursor_col = input.cursor_col;
    let refusal = input.refusal;
    let prefix = "▎ ";
    let prefix_width = display_width(prefix) as u16;
    let avail = width.saturating_sub(prefix_width) as usize;
    let empty = body.is_empty();
    let shown = if empty {
        fit_placeholder(placeholder, avail)
    } else {
        present_line(body, avail)
    };
    let style = if empty { style_dim() } else { style_bold() };
    let mut spans = vec![
        Span::styled(prefix, style_bold()),
        Span::styled(shown.clone(), style),
    ];
    if let Some(refusal) = refusal {
        // AC-13: the line owns its refusal. It paints as a dim tail on the input
        // line itself — the refusal only ever sets on a draft that is empty after
        // trim, so it never crowds out real text.
        let room = avail.saturating_sub(display_width(&shown) + 1);
        spans.push(Span::styled(
            format!(" {}", present_line(refusal, room)),
            style_dim(),
        ));
    }
    put_line(
        frame,
        surface,
        row,
        width,
        &bound_line(Line::from(spans), width as usize),
    );
    let caret_row = row
        .checked_sub(input.cursor_row_offset.min(above_count))
        .unwrap_or(row);
    place_edit_cursor(
        frame,
        local_rect(
            surface,
            Rect::new(
                prefix_width.min(width.saturating_sub(1)),
                caret_row,
                width.saturating_sub(prefix_width),
                1,
            ),
        ),
        cursor_col,
    );
}

/// Paint a shared input-slot message in its reserved blank row, never over the cursor.
fn paint_bottom_input_message(
    frame: &mut Frame<'_>,
    surface: Rect,
    row: u16,
    width: u16,
    message: &str,
) {
    put_line(
        frame,
        surface,
        row,
        width,
        &bound_line(
            Line::from(Span::styled(
                present_line(message, width as usize),
                style_reverse_bold(),
            )),
            width as usize,
        ),
    );
}

/// Rows beyond the status row that an idle context needs to wrap rather than truncate.
///
/// The reservation depends only on the context itself, never on transient state: a status
/// message, the palette, Help, a picker, or a confirmation card leaves the list height
/// unchanged. Only surfaces that already own the bottom rows keep the single status line:
/// the task page and its editors size their content against the standard footer, and a
/// bottom input slot (search, quick-add) reserves its own rows.
fn idle_context_extra_rows(model: &QueueFrameModel<'_>, geo: &TierGeometry) -> u16 {
    let owns_bottom = matches!(
        model.overlay,
        QueueOverlay::TaskPage { .. }
            | QueueOverlay::EditTitle { .. }
            | QueueOverlay::EditNotes { .. }
    ) || bottom_input_slot(&model.overlay).is_some();
    if owns_bottom || geo.status_row.is_none() {
        return 0;
    }
    let rows = if model.projects_index && !model.has_update_notice {
        // The index names the cursor row's path; reserve for the longest so moving the
        // cursor never resizes the list under it.
        (0..model.projects.len().max(1))
            .map(|cursor| {
                let mut context = model
                    .projects
                    .get(cursor)
                    .map(|row| format!(" {}", row.path))
                    .unwrap_or_default();
                push_pinned_search(model, &mut context);
                idle_context_rows(&context, geo.row_width).len()
            })
            .chain(
                model
                    .title_edit_path
                    .map(|path| idle_context_rows(&format!(" {path}"), geo.row_width).len()),
            )
            .max()
            .unwrap_or(1) as u16
    } else {
        idle_context_rows(&idle_context(model), geo.row_width).len() as u16
    };
    let reserve = model.reserve_context.as_ref().map_or(0, |context| {
        let mut context = context.clone();
        push_pinned_search(model, &mut context);
        idle_context_rows(&context, geo.row_width).len() as u16
    });
    rows.max(reserve)
        .saturating_sub(1)
        .min(geo.viewport_height.saturating_sub(1))
}

/// The idle context wrapped at the row width, each row led by the status line's one-cell
/// indent.
fn idle_context_rows(idle: &str, width: u16) -> Vec<String> {
    let room = (width as usize).saturating_sub(1).max(1);
    wrapped_rows(idle.trim_start(), room)
        .into_iter()
        .map(|row| format!(" {row}"))
        .collect()
}

fn idle_context(model: &QueueFrameModel<'_>) -> String {
    if let Some(path) = model.title_edit_path {
        return format!(" {path}");
    }
    let mut context = if model.projects_index && !model.has_update_notice {
        // The index's status row names the selected project's full path; rows carry
        // only the basename. A release notice owns the idle slot on every surface.
        index_selected_path(model)
    } else {
        model.context.clone()
    };
    push_pinned_search(model, &mut context);
    context
}

/// A pinned board query rides the idle context (` · /query`).
fn push_pinned_search(model: &QueueFrameModel<'_>, context: &mut String) {
    if model.search_pinned && !model.search_query.trim().is_empty() {
        context.push_str(" · /");
        context.push_str(model.search_query.trim());
    }
}

/// The projects index's idle status: the selected row's stored path, so same-named
/// projects stay distinguishable without crowding the rows.
fn index_selected_path(model: &QueueFrameModel<'_>) -> String {
    model
        .projects
        .get(model.projects_cursor)
        .map(|row| format!(" {}", row.path))
        .unwrap_or_default()
}

/// The status line, plus the `ctrl+u undo` control's (column, width) inside it when the
/// delete-recovery notice actually painted one that survived clipping.
///
/// `undo_offset` is the column the caller's own composition put
/// [`crate::ui::board::DELETE_NOTICE_UNDO`] at inside `message` (see
/// [`QueueFrameModel::status_undo_offset`]), not a position this function locates itself:
/// `message` is partly user text (the deleted task's title), so a `find` for the control's
/// literal words here would resolve to whichever occurrence came first in that text rather
/// than the one actually painted. The one thing this function still verifies is that the
/// control survived the row's own width clipping, exactly as the pre-fix code did for a
/// control it had located by search.
fn paint_status_line(
    message: Option<&str>,
    undo_offset: Option<usize>,
    undo_width: Option<usize>,
    idle: &str,
    width: u16,
    hint: Option<StatusHint<'_>>,
) -> (Line<'static>, Option<(u16, u16)>) {
    let (left, left_style, undo_hit) = if let Some(msg) = message {
        let text = format!(" {msg}");
        let shown = present_line(&text, width as usize);
        let control_w = undo_width.unwrap_or_default();
        // The leading space `text` adds ahead of `message` shifts the offset by one column.
        let undo_hit = undo_offset.and_then(|offset| {
            let x = offset.saturating_add(1);
            if x.saturating_add(control_w) <= display_width(&shown) {
                Some((x as u16, control_w as u16))
            } else {
                None
            }
        });
        (shown, strip_color(style_bold()), undo_hit)
    } else {
        (present_line(idle, width as usize), style_dim(), None)
    };
    let left_w = display_width(&left);
    // The left text always wins the row. The hint drops its crumb first, then its keys.
    let right = hint.and_then(|hint| {
        let fits = |text: &str| left_w + 2 + display_width(text) < width as usize;
        let with_crumb = hint
            .crumb
            .map(|crumb| {
                if hint.keys.is_empty() {
                    crumb.to_string()
                } else {
                    format!("{crumb}    {}", hint.keys)
                }
            })
            .filter(|text| fits(text));
        with_crumb
            .or_else(|| (!hint.keys.is_empty() && fits(hint.keys)).then(|| hint.keys.to_string()))
    });
    let right_w = right.as_deref().map(display_width).unwrap_or(0);
    let trailing = usize::from(right.is_some());
    let pad_w = (width as usize)
        .saturating_sub(left_w)
        .saturating_sub(right_w)
        .saturating_sub(trailing);
    let mut spans = vec![
        Span::styled(left, left_style),
        Span::styled(" ".repeat(pad_w), style_plain()),
    ];
    if let Some(right) = right {
        spans.push(Span::styled(right, style_dim()));
        spans.push(Span::styled(" ", style_plain()));
    }
    (bound_line(Line::from(spans), width as usize), undo_hit)
}

/// Measured selector tabs. Desk and Projects are reserved controls, so only the
/// middle project label is shortened at narrow widths. The same result drives paint,
/// wrapping, and hit regions.
fn selector_tab_texts(model: &QueueFrameModel<'_>, width: usize) -> [(NavTab, String); 3] {
    let desk = " desk ".to_string();
    let projects = " projects ".to_string();
    let arrow = if model.nav.slot2_project {
        " ▾ "
    } else {
        " ▸ "
    };
    let middle_budget = width
        .saturating_sub(display_width(&desk))
        .saturating_sub(display_width(&projects))
        .saturating_sub(6);
    let name_budget = middle_budget
        .saturating_sub(1)
        .saturating_sub(display_width(arrow));
    let middle = format!(
        " {}{arrow}",
        present_line(&model.nav.slot2_label, name_budget)
    );
    [
        (NavTab::Desk, desk),
        (NavTab::ProjectBoard, middle),
        (NavTab::Projects, projects),
    ]
}

/// Whether the destination control needs a dedicated row to keep tabs and its selected
/// value readable without overlap, especially at the 40-column operating floor.
fn selector_chip_wraps(model: &QueueFrameModel<'_>, width: u16) -> bool {
    let controls = selector_controls(model, width);
    !controls.is_empty()
        && selector_tabs_width(model, width) + controls_width(&controls) > width as usize
}

fn selector_tabs_width(model: &QueueFrameModel<'_>, width: u16) -> usize {
    selector_tab_texts(model, width as usize)
        .iter()
        .map(|(_, tab)| display_width(tab))
        .sum::<usize>()
        + 6
}

/// The header's controls, left to right: group, sort, and the destination chip (filter or
/// View). `compact` spells the layout pair by key (`g:thread ▾ s:recent ▾`). `idle` keeps
/// each control sitting at its own default (`group: none`, `sort: recent`, the unfiltered
/// desk's `all`); without it only the controls that say something remain.
fn header_controls(
    model: &QueueFrameModel<'_>,
    compact: bool,
    idle: bool,
) -> Vec<(QueueHitTarget, String)> {
    let mut controls = Vec::new();
    if let Some(layout) = model.nav.layout.as_ref() {
        let (group, sort) = if compact {
            ("g:", "s:")
        } else {
            ("group: ", "sort: ")
        };
        if let Some(word) = layout.group.filter(|_| idle || !layout.group_is_default()) {
            controls.push((
                QueueHitTarget::NavGroup,
                format!(" {group}{word} \u{25be} "),
            ));
        }
        if idle || !layout.sort_is_default() {
            controls.push((
                QueueHitTarget::NavSort,
                format!(" {sort}{} \u{25be} ", layout.sort),
            ));
        }
    }
    if let Some(chip) = model.nav.chip.as_ref() {
        if idle || !chip.optional {
            controls.push((
                QueueHitTarget::NavChip,
                format!(" {} \u{25be} ", chip.label),
            ));
        }
    }
    controls
}

/// The first of the header's spellings that fits `room` cells, in order: every control in
/// full words, every control keyed, then only the non-default controls in full words and
/// keyed. Defaults always drop before anything that says something. When nothing fits,
/// the keyed non-default set is returned and the painter drops its leading controls, so
/// the filter goes last.
fn fitted_controls(model: &QueueFrameModel<'_>, room: usize) -> Vec<(QueueHitTarget, String)> {
    for (idle, compact) in [(true, false), (true, true), (false, false)] {
        let controls = header_controls(model, compact, idle);
        if controls_width(&controls) <= room {
            return controls;
        }
    }
    header_controls(model, true, false)
}

/// The selector row's right-side controls: the widest spelling that fits beside the tabs
/// ([`fitted_controls`]). When even the non-default controls do not fit there, they take
/// their own row under the tabs, where defaults rejoin them if the row has room; when
/// every control sits at its default, nothing costs a row. `g`, `s` and `t` always open
/// their pickers either way.
fn selector_controls(model: &QueueFrameModel<'_>, width: u16) -> Vec<(QueueHitTarget, String)> {
    let beside = (width as usize).saturating_sub(selector_tabs_width(model, width));
    let controls = fitted_controls(model, beside);
    if controls_width(&controls) <= beside {
        return controls;
    }
    if header_controls(model, true, false).is_empty() {
        return Vec::new();
    }
    fitted_controls(model, width as usize)
}

fn controls_width(controls: &[(QueueHitTarget, String)]) -> usize {
    controls
        .iter()
        .map(|(_, text)| display_width(text))
        .sum::<usize>()
        + controls.len().saturating_sub(1)
}

/// Paint `controls` right-aligned after `left_width` cells already used, pushing hits.
/// When they do not all fit, the leading controls (the layout indicator) drop first;
/// the chip is clipped only when it alone exceeds the row.
fn push_selector_controls(
    spans: &mut Vec<Span<'static>>,
    hits: &mut Vec<(QueueHitTarget, u16, u16)>,
    mut controls: Vec<(QueueHitTarget, String)>,
    left_width: usize,
    width: usize,
) {
    while controls.len() > 1 && left_width + controls_width(&controls) > width {
        controls.remove(0);
    }
    let room = width.saturating_sub(left_width);
    let shown: Vec<(QueueHitTarget, String)> = controls
        .into_iter()
        .map(|(target, text)| (target, present_line(&text, room)))
        .collect();
    let total = controls_width(&shown).min(room);
    let mut x = left_width + room.saturating_sub(total);
    spans.push(Span::styled(" ".repeat(x - left_width), style_plain()));
    for (index, (target, text)) in shown.into_iter().enumerate() {
        if index > 0 {
            spans.push(Span::styled(" ".to_string(), style_plain()));
            x += 1;
        }
        let w = display_width(&text);
        hits.push((target, x as u16, w.max(1) as u16));
        spans.push(Span::styled(text, style_dim()));
        x += w;
    }
}

/// Active tab labels keep a cell of padding for hit targets; underline only the word,
/// never the padding or the slot-2 chevron.
fn push_selector_tab_spans(spans: &mut Vec<Span<'static>>, text: &str, active: bool) {
    if !active {
        spans.push(Span::styled(text.to_string(), style_dim()));
        return;
    }
    let chevron_at = text
        .char_indices()
        .rev()
        .find_map(|(i, ch)| (ch == '\u{25be}' || ch == '\u{25b8}').then_some(i));
    let (label_part, chevron_part) = match chevron_at {
        Some(i) => {
            let label_end = text[..i]
                .rfind(|ch: char| !ch.is_whitespace())
                .map(|j| j + text[j..].chars().next().map(char::len_utf8).unwrap_or(0))
                .unwrap_or(0);
            (&text[..label_end], &text[label_end..])
        }
        None => (text, ""),
    };
    let trimmed = label_part.trim();
    if trimmed.is_empty() {
        spans.push(Span::styled(text.to_string(), style_heading()));
        return;
    }
    let start = label_part.find(trimmed).expect("trim is a substring");
    let end = start + trimmed.len();
    if start > 0 {
        spans.push(Span::styled(label_part[..start].to_string(), style_plain()));
    }
    spans.push(Span::styled(trimmed.to_string(), style_heading()));
    if end < label_part.len() {
        spans.push(Span::styled(label_part[end..].to_string(), style_plain()));
    }
    if !chevron_part.is_empty() {
        spans.push(Span::styled(chevron_part.to_string(), style_bold()));
    }
}

/// Paint the selector row's persistent tabs. Tabs never disappear, so `1`/`2`/`3`
/// keep their keyboard mappings even though the digit labels are not shown.
fn paint_selector_row(
    model: &QueueFrameModel<'_>,
    geo: &TierGeometry,
) -> (Line<'static>, Vec<(QueueHitTarget, u16, u16)>) {
    let width = geo.row_width as usize;
    let mut hits = Vec::new();
    if width == 0 {
        return (Line::from(""), hits);
    }

    let mut spans: Vec<Span<'static>> = Vec::new();
    let mut left_width = 0usize;
    let tabs = selector_tab_texts(model, width);
    for (index, (tab, text)) in tabs.iter().enumerate() {
        if index > 0 {
            spans.push(Span::styled(" \u{b7} ".to_string(), style_dim()));
            left_width += 3;
        }
        let active = model.nav.active == *tab;
        let shown = present_line(text, width.saturating_sub(left_width));
        let w = display_width(&shown);
        hits.push((
            QueueHitTarget::NavTab(*tab),
            left_width as u16,
            w.max(1) as u16,
        ));
        push_selector_tab_spans(&mut spans, &shown, active);
        left_width += w;
    }

    // The active destination's control rides the row's right side when it fits. Narrow
    // frames paint it on the dedicated row added by `draw_queue_frame_impl`.
    if !selector_chip_wraps(model, geo.row_width) {
        let controls = selector_controls(model, geo.row_width);
        if !controls.is_empty() {
            push_selector_controls(&mut spans, &mut hits, controls, left_width, width);
        }
    }

    (bound_line(Line::from(spans), width), hits)
}

/// The header controls' own rows under the tabs: one row when the controls fit it (leading
/// controls drop first, as beside the tabs). A chip wider than the whole row, a long
/// `#thread @assignee` filter, wraps at word boundaries onto further right-aligned rows
/// instead of truncating, the chevron closing the last row.
fn selector_chip_rows(
    model: &QueueFrameModel<'_>,
    width: u16,
) -> Vec<Vec<(QueueHitTarget, String)>> {
    let width_cells = width as usize;
    let mut controls = selector_controls(model, width);
    while controls.len() > 1 && controls_width(&controls) > width_cells {
        controls.remove(0);
    }
    if controls.is_empty() {
        return Vec::new();
    }
    let chip_label = model.nav.chip.as_ref().map(|chip| chip.label.clone());
    match (controls.as_slice(), chip_label) {
        ([(QueueHitTarget::NavChip, text)], Some(label)) if display_width(text) > width_cells => {
            let room = width_cells.saturating_sub(4).max(1);
            let rows = wrapped_rows(&label, room);
            let last = rows.len().saturating_sub(1);
            rows.into_iter()
                .enumerate()
                .map(|(index, row)| {
                    let text = if index == last {
                        format!(" {row} \u{25be} ")
                    } else {
                        format!(" {row}   ")
                    };
                    vec![(QueueHitTarget::NavChip, text)]
                })
                .collect()
        }
        _ => vec![controls],
    }
}

/// One painted header control row: its line and its hits as (target, x, width).
type ControlRow = (Line<'static>, Vec<(QueueHitTarget, u16, u16)>);

/// One right-aligned line per header control row, with its hits.
fn paint_selector_chip(model: &QueueFrameModel<'_>, width: u16) -> Vec<ControlRow> {
    selector_chip_rows(model, width)
        .into_iter()
        .map(|controls| {
            let mut spans = Vec::new();
            let mut hits = Vec::new();
            push_selector_controls(&mut spans, &mut hits, controls, 0, width as usize);
            (bound_line(Line::from(spans), width as usize), hits)
        })
        .collect()
}

fn mutating_verb_key(key: &str) -> bool {
    matches!(
        key,
        "s" | "d" | "o" | "b" | "r" | "x" | "a" | "e" | "u" | "n" | "f" | "g" | "q"
    )
}

/// The short label a verb falls back to when the full bar outgrows its row; Help keeps the
/// full wording.
fn compact_verb_label(label: &str) -> &str {
    match label {
        "save step" | "add step" => "step",
        "save all" => "save",
        _ => label,
    }
}

/// Verb bar: ` key label · key label …`, trimmed to `budget` entries.
///
/// Returns hit regions as (verb_index, x, width).
fn paint_verb_bar(
    entries: &[VerbEntry<'_>],
    budget: usize,
    width: u16,
    prefix: bool,
) -> (Line<'static>, Vec<(usize, u16, u16)>) {
    let keys: Vec<String> = entries
        .iter()
        .map(|entry| {
            if prefix && mutating_verb_key(entry.key) {
                format!("ctrl+{}", entry.key)
            } else {
                entry.key.to_string()
            }
        })
        .collect();
    let fit = fit_verbs(entries, &keys, budget, width as usize, 1);
    paint_fitted_verbs(entries, &keys, &fit, 1, style_plain())
}

/// The separator between footer entries, and the one a footer too narrow for its essentials
/// falls back to.
const VERB_SEPARATOR: &str = " · ";
const VERB_SEPARATOR_TIGHT: &str = " ";

/// Which entries a footer row paints, and how tightly. Entries are whole or absent, never cut.
#[derive(Debug, Clone, PartialEq, Eq)]
struct FittedVerbs {
    /// Indices into the declared entries, in declared order.
    kept: Vec<usize>,
    /// Short labels ([`compact_verb_label`]) in place of the full wording.
    compact: bool,
    /// The lead padding and ` · ` separators are gone: the essentials alone did not fit.
    tight: bool,
}

/// Fit one footer row of `entries` (painted with `keys`) into `width` cells after a `lead`
/// of padding. Every footer, verb bar and card legend alike, goes through here: at most
/// `budget` entries, then full labels, then short labels, then one whole entry dropped by
/// [`VerbEntry::shed`] and both label lengths measured again, until the row fits.
/// Essentials that still do not fit lose `: commands` ([`COMMANDS_VERB`]), then the padding
/// and separators, and below that only the leading essentials that fit whole remain.
fn fit_verbs(
    entries: &[VerbEntry<'_>],
    keys: &[String],
    budget: usize,
    width: usize,
    lead: usize,
) -> FittedVerbs {
    let painted = |kept: &[usize], compact: bool, tight: bool| -> usize {
        let (lead, separator) = if tight {
            (0, VERB_SEPARATOR_TIGHT)
        } else {
            (lead, VERB_SEPARATOR)
        };
        let labels: usize = kept
            .iter()
            .map(|&index| {
                let label = if compact {
                    compact_verb_label(entries[index].label)
                } else {
                    entries[index].label
                };
                display_width(&keys[index]) + 1 + display_width(label)
            })
            .sum();
        lead + labels + display_width(separator) * kept.len().saturating_sub(1)
    };
    // The next entry to go: the highest `shed`, the rightmost among equals. None once only
    // essentials remain.
    let shed_one = |kept: &mut Vec<usize>| -> bool {
        let next = kept
            .iter()
            .enumerate()
            .filter(|(_, &index)| entries[index].shed > 0)
            .max_by_key(|(position, &index)| (entries[index].shed, *position))
            .map(|(position, _)| position);
        next.map(|position| kept.remove(position)).is_some()
    };

    // Budget, then full labels, then short labels, then one shed at a time. `Err` carries the
    // essentials that still overflow.
    let shed_to_fit = |mut kept: Vec<usize>| -> Result<FittedVerbs, Vec<usize>> {
        while kept.len() > budget && shed_one(&mut kept) {}
        loop {
            for compact in [false, true] {
                if painted(&kept, compact, false) <= width {
                    return Ok(FittedVerbs {
                        kept,
                        compact,
                        tight: false,
                    });
                }
            }
            if !shed_one(&mut kept) {
                return Err(kept);
            }
        }
    };

    let all: Vec<usize> = (0..entries.len()).collect();
    let mut kept = match shed_to_fit(all.clone()) {
        Ok(fit) => return fit,
        Err(kept) => kept,
    };
    // Essentials that overflow give up `: commands` first, and the fit runs again from the
    // whole row, so a seat shed only to make room for it comes back.
    if kept.iter().any(|&index| entries[index] == COMMANDS_VERB) {
        let without: Vec<usize> = all
            .into_iter()
            .filter(|&index| entries[index] != COMMANDS_VERB)
            .collect();
        kept = match shed_to_fit(without) {
            Ok(fit) => return fit,
            Err(kept) => kept,
        };
    }
    while !kept.is_empty() && painted(&kept, true, true) > width {
        kept.pop();
    }
    FittedVerbs {
        kept,
        compact: true,
        tight: true,
    }
}

/// Paint a fitted footer row: bold keys, `label_style` labels, dim separators. Returns hit
/// regions as (declared entry index, x, width), so a click still names the entry it shows.
fn paint_fitted_verbs(
    entries: &[VerbEntry<'_>],
    keys: &[String],
    fit: &FittedVerbs,
    lead: usize,
    label_style: Style,
) -> (Line<'static>, Vec<(usize, u16, u16)>) {
    let (lead, separator) = if fit.tight {
        (0, VERB_SEPARATOR_TIGHT)
    } else {
        (lead, VERB_SEPARATOR)
    };
    let mut spans: Vec<Span<'static>> = Vec::new();
    let mut hits = Vec::new();
    let mut x = lead as u16;
    if lead > 0 {
        spans.push(Span::styled(" ".repeat(lead), style_plain()));
    }
    for (position, &index) in fit.kept.iter().enumerate() {
        if position > 0 {
            spans.push(Span::styled(separator.to_string(), style_dim()));
            x = x.saturating_add(display_width(separator) as u16);
        }
        let key = keys[index].clone();
        let key_w = display_width(&key) as u16;
        let label = if fit.compact {
            compact_verb_label(entries[index].label)
        } else {
            entries[index].label
        };
        let label = format!(" {label}");
        let label_w = display_width(&label) as u16;
        hits.push((index, x, key_w.saturating_add(label_w)));
        spans.push(Span::styled(key, style_bold()));
        spans.push(Span::styled(label, label_style));
        x = x.saturating_add(key_w).saturating_add(label_w);
    }
    (Line::from(spans), hits)
}

/// The row label: `#thread · project`, each part only when its flag is set.
fn row_label(
    task: &Task,
    thread: bool,
    project: bool,
    names: &crate::scope::ProjectNames<'_>,
) -> String {
    let thread = thread
        .then(|| task.thread.as_deref().map(|name| format!("#{name}")))
        .flatten();
    let project = project.then(|| match &task.scope {
        TaskScope::Project { path } => names
            .title(path)
            .unwrap_or_else(|| short_project(path))
            .to_string(),
        TaskScope::Global => "desk".to_string(),
    });
    fit_row_meta(None, None, thread, project)
}

/// Keep the genuine project/thread attribution intact. Relative ages belong to task-page
/// information, not task rows, so metadata has no fixed age reserve or artificial cap.
fn fit_row_meta(
    assignee: Option<String>,
    base: Option<String>,
    thread: Option<String>,
    project: Option<String>,
) -> String {
    [assignee, base, thread, project]
        .into_iter()
        .flatten()
        .filter(|value| !value.is_empty())
        .collect::<Vec<_>>()
        .join(" · ")
}

pub(crate) fn format_age(now: SystemTime, then: SystemTime) -> String {
    let age = now.duration_since(then).unwrap_or_default();
    let secs = age.as_secs();
    note_age_change(age);
    if secs < 60 {
        format!("{secs}s")
    } else if secs < 3600 {
        format!("{}m", secs / 60)
    } else if secs < 86400 {
        format!("{}h", secs / 3600)
    } else {
        format!("{}d", secs / 86400)
    }
}

thread_local! {
    /// The soonest moment an age painted since the last [`take_age_change`] reads differently.
    static NEXT_AGE_CHANGE: std::cell::Cell<Option<std::time::Instant>> =
        const { std::cell::Cell::new(None) };
}

/// Record when `age`, as [`format_age`] prints it, next changes: the next second under a
/// minute, the next whole minute under an hour, and so on.
fn note_age_change(age: Duration) {
    let secs = age.as_secs();
    let unit = match secs {
        0..60 => 1,
        60..3600 => 60,
        3600..86400 => 3600,
        _ => 86400,
    };
    let next = Duration::from_secs((secs / unit + 1) * unit);
    let at = std::time::Instant::now() + next.saturating_sub(age);
    NEXT_AGE_CHANGE.with(|cell| {
        if cell.get().is_none_or(|soonest| at < soonest) {
            cell.set(Some(at));
        }
    });
}

/// Take the soonest moment a painted age changes, clearing it for the next frame. The board
/// loop repaints an idle frame then, so `5s` keeps counting without a paint every tick.
pub(crate) fn take_age_change() -> Option<std::time::Instant> {
    NEXT_AGE_CHANGE.with(std::cell::Cell::take)
}

#[cfg(test)]
mod age_change_tests {
    use super::{format_age, take_age_change};
    use std::time::{Duration, Instant, SystemTime};

    /// How long after now the soonest painted age changes, after painting `ages`.
    fn next_change(ages: &[Duration]) -> Duration {
        let now = SystemTime::now();
        let _ = take_age_change();
        let start = Instant::now();
        for age in ages {
            format_age(now, now - *age);
        }
        take_age_change()
            .expect("an age was painted")
            .duration_since(start)
    }

    #[test]
    fn a_painted_age_asks_for_a_frame_when_its_label_next_changes() {
        let near = |got: Duration, want: Duration| {
            let off = got.abs_diff(want);
            assert!(off < Duration::from_millis(100), "{got:?} vs {want:?}");
        };
        near(
            next_change(&[Duration::from_millis(5_250)]),
            Duration::from_millis(750),
        );
        near(
            next_change(&[Duration::from_secs(61)]),
            Duration::from_secs(59),
        );
        near(
            next_change(&[Duration::from_secs(3_600)]),
            Duration::from_secs(3_600),
        );
        near(
            next_change(&[Duration::from_secs(90_000)]),
            Duration::from_secs(82_800),
        );
        // The soonest of several wins.
        near(
            next_change(&[Duration::from_secs(4_000), Duration::from_secs(125)]),
            Duration::from_secs(55),
        );
        let _ = format_age(SystemTime::now(), SystemTime::now());
        assert!(take_age_change().is_some());
        assert!(take_age_change().is_none(), "taking clears it");
    }
}

pub(crate) fn short_project(path: &str) -> &str {
    Path::new(path)
        .file_name()
        .and_then(|s| s.to_str())
        .filter(|s| !s.is_empty())
        .unwrap_or(path)
}

fn put_line(frame: &mut Frame<'_>, area: Rect, row: u16, width: u16, line: &Line<'_>) {
    put_line_at(frame, area, Rect::new(0, row, width, 1), line);
}

/// Paint `line` at an arbitrary local single-row `rect`, padding with plain spaces to
/// `rect.width` so whatever the surface painted underneath cannot bleed through.
fn put_line_at(frame: &mut Frame<'_>, area: Rect, rect: Rect, line: &Line<'_>) {
    let rect = local_rect(area, rect);
    if rect.width == 0 || rect.height == 0 {
        return;
    }
    let w = rect.width as usize;
    let width = line.width();
    if width >= w {
        paint_line_in(frame.buffer_mut(), rect, line);
        return;
    }
    let buf = frame.buffer_mut();
    let row = rect.intersection(buf.area);
    if row.is_empty() {
        return;
    }
    // As a `Paragraph` of the line's spans plus a plain padding span: a line rebuilt from its
    // spans keeps neither the line's own style nor its alignment.
    let pad = Span::styled(" ".repeat(w - width), style_plain());
    write_graphemes(
        buf,
        row,
        || {
            line.spans
                .iter()
                .chain(std::iter::once(&pad))
                .flat_map(|span| span.styled_graphemes(Style::default()))
        },
        Alignment::Left,
    );
}

/// Reset every cell in `area` (clipped to the buffer) to a blank default cell.
pub(crate) fn clear_area(buf: &mut Buffer, area: Rect) {
    let area = area.intersection(buf.area);
    if area.is_empty() {
        return;
    }
    for x in area.left()..area.right() {
        for y in area.top()..area.bottom() {
            buf[(x, y)].reset();
        }
    }
}

/// Paint `text` without wrapping into `area`, matching `ratatui::widgets::Paragraph`.
pub(crate) fn paint_paragraph<'a>(
    buf: &mut Buffer,
    area: Rect,
    text: impl Into<Text<'a>>,
    style: Style,
) {
    let area = area.intersection(buf.area);
    if area.is_empty() {
        return;
    }
    buf.set_style(area, style);
    let text = text.into();
    for (row, line) in text.lines.iter().enumerate().take(area.height as usize) {
        let row_rect = Rect::new(area.x, area.y.saturating_add(row as u16), area.width, 1);
        let alignment = line.alignment.unwrap_or(Alignment::Left);
        write_graphemes(
            buf,
            row_rect,
            || line.styled_graphemes(text.style),
            alignment,
        );
    }
}

/// Inner rect of a 1-cell bordered box, matching `Block::bordered().inner(area)`.
pub(crate) fn bordered_inner(area: Rect) -> Rect {
    let mut inner = area;
    inner.x = inner.x.saturating_add(1).min(inner.right());
    inner.width = inner.width.saturating_sub(1);
    inner.y = inner.y.saturating_add(1).min(inner.bottom());
    inner.height = inner.height.saturating_sub(1);
    inner.width = inner.width.saturating_sub(1);
    inner.height = inner.height.saturating_sub(1);
    inner
}

/// Paint a plain 1-cell border with a top-left title, matching
/// `Block::bordered().border_style(border_style).title(title)`.
pub(crate) fn draw_bordered_box(
    buf: &mut Buffer,
    area: Rect,
    border_style: Style,
    title: Line<'_>,
) {
    let area = area.intersection(buf.area);
    if area.is_empty() {
        return;
    }
    let border = ratatui_core::symbols::border::PLAIN;
    let left = area.left();
    let top = area.top();
    let right = area.right().saturating_sub(1);
    let bottom = area.bottom().saturating_sub(1);
    for y in top..=bottom {
        buf[(left, y)]
            .set_symbol(border.vertical_left)
            .set_style(border_style);
        buf[(right, y)]
            .set_symbol(border.vertical_right)
            .set_style(border_style);
    }
    for x in left..=right {
        buf[(x, top)]
            .set_symbol(border.horizontal_top)
            .set_style(border_style);
        buf[(x, bottom)]
            .set_symbol(border.horizontal_bottom)
            .set_style(border_style);
    }
    buf[(right, bottom)]
        .set_symbol(border.bottom_right)
        .set_style(border_style);
    buf[(right, top)]
        .set_symbol(border.top_right)
        .set_style(border_style);
    buf[(left, bottom)]
        .set_symbol(border.bottom_left)
        .set_style(border_style);
    buf[(left, top)]
        .set_symbol(border.top_left)
        .set_style(border_style);

    let title_area = Rect {
        x: left.saturating_add(1),
        y: top,
        width: area.width.saturating_sub(2),
        height: 1,
    };
    if !title_area.is_empty() {
        let title_width = u16::try_from(title.width()).unwrap_or(u16::MAX);
        let title_rect = Rect {
            width: title_width.min(title_area.width),
            ..title_area
        };
        ratatui_core::widgets::Widget::render(&title, title_rect, buf);
    }
}

/// Paint `line` into the first row of `rect` exactly as `Paragraph::new(line)` renders it: the
/// line's own style and alignment, cut at the row's width, nothing padded.
pub(crate) fn paint_line_in(buf: &mut Buffer, rect: Rect, line: &Line<'_>) {
    let row = rect.intersection(buf.area);
    if row.is_empty() {
        return;
    }
    let alignment = line.alignment.unwrap_or(Alignment::Left);
    write_graphemes(
        buf,
        row,
        || line.styled_graphemes(Style::default()),
        alignment,
    );
}

/// Write one row of graphemes exactly as a `Paragraph` without wrapping does: graphemes wider
/// than the row are skipped, the row is cut at the first that does not fit, zero-width ones
/// paint nothing, and each written cell takes its grapheme's symbol and is patched with its
/// style. Cells a wide grapheme covers are left as they were.
fn write_graphemes<'a, I>(
    buf: &mut Buffer,
    row: Rect,
    graphemes: impl Fn() -> I,
    alignment: Alignment,
) where
    I: Iterator<Item = ratatui_core::text::StyledGrapheme<'a>>,
{
    use ratatui_core::buffer::CellWidth;
    let max = row.width;
    let fitting = || {
        let mut used = 0u16;
        graphemes().map_while(move |grapheme| {
            let width = grapheme.symbol.cell_width();
            if width > max {
                // Wider than the whole row: skipped, and the row goes on.
                return Some(None);
            }
            if used + width > max {
                return None;
            }
            used += width;
            Some(Some((grapheme, width)))
        })
    };
    let mut x = match alignment {
        Alignment::Left => 0,
        _ => {
            let line_width: u16 = fitting().flatten().map(|(_, width)| width).sum();
            match alignment {
                Alignment::Center => (max / 2).saturating_sub(line_width / 2),
                Alignment::Right => max.saturating_sub(line_width),
                Alignment::Left => 0,
            }
        }
    };
    for (grapheme, width) in fitting().flatten() {
        if width == 0 {
            continue;
        }
        let symbol = if grapheme.symbol.is_empty() {
            " "
        } else {
            grapheme.symbol
        };
        buf[(row.x + x, row.y)]
            .set_symbol(symbol)
            .set_style(grapheme.style);
        x += width;
    }
}

#[cfg(test)]
mod put_line_tests {
    use super::*;
    use ratatui_core::backend::TestBackend;
    use ratatui_core::terminal::Terminal;

    /// Independent reference using `ratatui_core::widgets::Widget::render` on `Line`
    /// instead of our `paint_paragraph`/`write_graphemes` path.
    fn paragraph_put_line_at(frame: &mut Frame<'_>, area: Rect, rect: Rect, line: Line<'static>) {
        use ratatui_core::widgets::Widget as _;
        let rect = local_rect(area, rect);
        if rect.width == 0 || rect.height == 0 {
            return;
        }
        let buf = frame.buffer_mut();
        let row = rect.intersection(buf.area);
        if row.is_empty() {
            return;
        }
        buf.set_style(row, Style::default());
        let w = rect.width as usize;
        if line.width() >= w {
            // `Line::render` skips from the left on overflowed Center/Right lines,
            // whereas `Paragraph` without wrapping starts at column 0 and clips right.
            let mut clipped = line;
            if clipped.width() > row.width as usize {
                clipped.alignment = Some(Alignment::Left);
            }
            (&clipped).render(row, buf);
            return;
        }
        let pad = w - line.width();
        let mut spans: Vec<Span<'static>> = line.spans.into_iter().collect();
        spans.push(Span::styled(" ".repeat(pad), style_plain()));
        let padded = Line::from(spans);
        (&padded).render(row, buf);
    }

    /// A screen already painted with styled cells, so untouched and patched cells show.
    fn dirty(width: u16, height: u16) -> Terminal<TestBackend> {
        let mut terminal = Terminal::new(TestBackend::new(width, height)).expect("terminal");
        terminal
            .draw(|frame| {
                let buf = frame.buffer_mut();
                for y in 0..height {
                    for x in 0..width {
                        let cell = &mut buf[(x, y)];
                        cell.set_symbol(if (x + y) % 3 == 0 { "#" } else { "~" });
                        cell.set_style(
                            Style::default()
                                .fg(Color::Red)
                                .bg(Color::Blue)
                                .add_modifier(Modifier::ITALIC),
                        );
                    }
                }
            })
            .expect("fill");
        terminal
    }

    fn paint(width: u16, area: Rect, rect: Rect, line: &Line<'static>, reference: bool) -> Buffer {
        let mut terminal = dirty(width, 4);
        let mut out = None;
        terminal
            .draw(|frame| {
                // Keep the dirty cells: draw starts from a reset buffer, so refill it.
                let buf = frame.buffer_mut();
                for y in 0..4 {
                    for x in 0..width {
                        let cell = &mut buf[(x, y)];
                        cell.set_symbol(if (x + y) % 3 == 0 { "#" } else { "~" });
                        cell.set_style(
                            Style::default()
                                .fg(Color::Red)
                                .bg(Color::Blue)
                                .add_modifier(Modifier::ITALIC),
                        );
                    }
                }
                if reference {
                    paragraph_put_line_at(frame, area, rect, line.clone());
                } else {
                    put_line_at(frame, area, rect, line);
                }
                out = Some(frame.buffer_mut().clone());
            })
            .expect("draw");
        out.expect("painted")
    }

    #[test]
    fn put_line_at_paints_exactly_what_a_paragraph_painted() {
        let bold = Style::default().add_modifier(Modifier::BOLD);
        let dim = Style::default().add_modifier(Modifier::DIM);
        let reversed = Style::default().add_modifier(Modifier::REVERSED);
        let unbold = Style::default().remove_modifier(Modifier::ITALIC);
        // Lines where `ratatui_core::widgets::Widget::render` on `Line` matches `Paragraph`
        // cell-for-cell (wide CJK trailing cells, zero-width graphemes, and overflowed
        // Center/Right differ in `Line::render` and are asserted explicitly below).
        let lines: Vec<Line<'static>> = vec![
            Line::from(""),
            Line::from("plain"),
            Line::from("exactly ten"),
            Line::from("a much longer line than any row here holds"),
            Line::from(vec![
                Span::styled("bold ", bold),
                Span::styled("dim", dim),
                Span::raw(" raw"),
            ]),
            Line::from(vec![Span::styled("line", bold), Span::raw(" styled")]).style(reversed),
            Line::from(vec![Span::styled("no italic", unbold)]).style(dim),
            Line::from("centered").alignment(Alignment::Center),
            Line::from("right").alignment(Alignment::Right),
            Line::from("centered and far too long to fit").alignment(Alignment::Center),
            Line::from("right and far too long to fit here").alignment(Alignment::Right),
            Line::from("tab\there esc\u{1b}[1m ctrl\u{7}"),
        ];
        let width = 24;
        let area = Rect::new(2, 1, 20, 3);
        let rects = [
            Rect::new(0, 0, 10, 1),
            Rect::new(3, 1, 7, 1),
            Rect::new(0, 2, 20, 1),
            Rect::new(18, 0, 6, 1),
            Rect::new(0, 0, 1, 1),
            Rect::new(0, 0, 2, 1),
            Rect::new(5, 1, 0, 1),
            Rect::new(4, 2, 3, 1),
        ];
        for line in &lines {
            for rect in rects {
                assert_eq!(
                    paint(width, area, rect, line, false),
                    paint(width, area, rect, line, true),
                    "{line:?} in {rect:?}"
                );
            }
        }

        // `Paragraph` leaves hidden trailing cells behind wide graphemes untouched and skips
        // graphemes wider than the whole row, whereas `Line::render` resets trailing cells.
        let wide = Line::from("ab漢字かな wide");
        let wide_buf = paint(width, area, Rect::new(0, 0, 10, 1), &wide, false);
        assert_eq!(wide_buf[(2, 1)].symbol(), "a");
        assert_eq!(wide_buf[(3, 1)].symbol(), "b");
        assert_eq!(wide_buf[(4, 1)].symbol(), "漢");
        assert_eq!(wide_buf[(5, 1)].symbol(), "#");
        assert_eq!(wide_buf[(5, 1)].fg, Color::Red);
        assert_eq!(wide_buf[(6, 1)].symbol(), "字");
        assert_eq!(wide_buf[(8, 1)].symbol(), "か");
        assert_eq!(wide_buf[(10, 1)].symbol(), "な");
        assert_eq!(wide_buf[(12, 1)].symbol(), "~");

        // Grapheme wider than a 1-cell row is skipped so following ASCII still paints.
        let narrow = Line::from("漢x");
        let narrow_buf = paint(width, area, Rect::new(0, 0, 1, 1), &narrow, false);
        assert_eq!(narrow_buf[(2, 1)].symbol(), "x");

        // Zero-width graphemes are skipped (matching `Paragraph`), unlike `Line::render` which
        // keeps them attached to the preceding cell symbol.
        let zw = Line::from("zero\u{200b}width\u{200d}joins");
        let zw_buf = paint(width, area, Rect::new(0, 0, 10, 1), &zw, false);
        assert_eq!(zw_buf[(5, 1)].symbol(), "o");
        assert_eq!(zw_buf[(6, 1)].symbol(), "w");

        // Overflowed Center/Right clips from column 0 (matching `Paragraph`), not from the left.
        for aligned in [
            Line::from("centered").alignment(Alignment::Center),
            Line::from("right").alignment(Alignment::Right),
        ] {
            let overflow_buf = paint(width, area, Rect::new(18, 0, 6, 1), &aligned, false);
            assert_eq!(
                overflow_buf[(20, 1)].symbol(),
                aligned.spans[0].content.get(..1).unwrap()
            );
            assert_eq!(
                overflow_buf[(21, 1)].symbol(),
                aligned.spans[0].content.get(1..2).unwrap()
            );
        }
    }

    #[test]
    fn clear_area_resets_intersection_only() {
        let mut buf = Buffer::with_lines(["xxxxx", "xxxxx", "xxxxx"]);
        buf[(1, 1)].set_style(style_bold());
        clear_area(&mut buf, Rect::new(1, 1, 10, 1));
        assert_eq!(buf[(0, 1)].symbol(), "x");
        assert_eq!(buf[(1, 1)].symbol(), " ");
        assert!(!buf[(1, 1)].modifier.contains(Modifier::BOLD));
        assert_eq!(buf[(4, 1)].symbol(), " ");
        assert_eq!(buf[(2, 0)].symbol(), "x");
        assert_eq!(buf[(2, 2)].symbol(), "x");
        // Fully out of bounds leaves everything untouched.
        clear_area(&mut buf, Rect::new(20, 20, 5, 5));
        assert_eq!(buf[(0, 1)].symbol(), "x");
    }

    #[test]
    fn bordered_inner_and_box_match_plain_border_geometry() {
        assert_eq!(bordered_inner(Rect::new(0, 0, 0, 0)), Rect::new(0, 0, 0, 0));
        assert_eq!(bordered_inner(Rect::new(2, 3, 1, 1)), Rect::new(3, 4, 0, 0));
        assert_eq!(bordered_inner(Rect::new(2, 3, 2, 2)), Rect::new(3, 4, 0, 0));
        assert_eq!(
            bordered_inner(Rect::new(2, 3, 10, 6)),
            Rect::new(3, 4, 8, 4)
        );
        assert_eq!(
            bordered_inner(Rect::new(u16::MAX, u16::MAX, 1, 1)),
            Rect::new(u16::MAX, u16::MAX, 0, 0)
        );

        let mut buf = Buffer::empty(Rect::new(0, 0, 8, 3));
        draw_bordered_box(
            &mut buf,
            Rect::new(0, 0, 8, 3),
            style_dim(),
            Line::from(Span::styled(" Hi ", style_bold())),
        );
        let rows: Vec<String> = (0..3)
            .map(|y| (0..8).map(|x| buf[(x, y)].symbol()).collect())
            .collect();
        assert_eq!(rows, vec!["┌ Hi ──┐", "│      │", "└──────┘"]);
        assert!(buf[(0, 0)].modifier.contains(Modifier::DIM));
        assert!(buf[(2, 0)].modifier.contains(Modifier::BOLD));

        // 1x1 box keeps top-left corner without panicking.
        let mut tiny = Buffer::empty(Rect::new(0, 0, 1, 1));
        draw_bordered_box(
            &mut tiny,
            Rect::new(0, 0, 1, 1),
            style_dim(),
            Line::from("X"),
        );
        assert_eq!(tiny[(0, 0)].symbol(), "┌");

        // Wide and zero-width titles delegate directly to `Line`'s `Widget::render`,
        // matching `Block::bordered().title(...)`.
        let mut uni = Buffer::empty(Rect::new(0, 0, 8, 3));
        let title = Line::from("漢a\u{200b}b");
        draw_bordered_box(&mut uni, Rect::new(0, 0, 8, 3), style_dim(), title.clone());
        let mut expected_uni = Buffer::empty(Rect::new(0, 0, 8, 3));
        draw_bordered_box(
            &mut expected_uni,
            Rect::new(0, 0, 8, 3),
            style_dim(),
            Line::from(""),
        );
        ratatui_core::widgets::Widget::render(&title, Rect::new(1, 0, 4, 1), &mut expected_uni);
        assert_eq!(uni, expected_uni);
    }

    #[test]
    fn paint_paragraph_applies_style_multiline_and_alignment() {
        let mut buf = Buffer::empty(Rect::new(0, 0, 8, 3));
        paint_paragraph(&mut buf, Rect::new(0, 0, 8, 2), "ab\ncd", style_dim());
        assert_eq!(buf[(0, 0)].symbol(), "a");
        assert_eq!(buf[(1, 0)].symbol(), "b");
        assert_eq!(buf[(7, 0)].symbol(), " ");
        assert!(buf[(7, 0)].modifier.contains(Modifier::DIM));
        assert_eq!(buf[(0, 1)].symbol(), "c");
        assert_eq!(buf[(1, 1)].symbol(), "d");
        assert!(!buf[(0, 2)].modifier.contains(Modifier::DIM));

        let mut aligned = Buffer::empty(Rect::new(0, 0, 6, 1));
        paint_paragraph(
            &mut aligned,
            Rect::new(0, 0, 6, 1),
            Line::from("ok").alignment(Alignment::Right),
            style_plain(),
        );
        let row: String = (0..6).map(|x| aligned[(x, 0)].symbol()).collect();
        assert_eq!(row, "    ok");
    }
}

pub(crate) use super::display_width;

fn bound_line(line: Line<'static>, max_width: usize) -> Line<'static> {
    if line.width() <= max_width {
        return line;
    }
    // Collapse to a single truncated plain span (should be rare).
    let plain: String = line.spans.iter().map(|s| s.content.as_ref()).collect();
    let style = line
        .spans
        .first()
        .map(|s| strip_color(s.style))
        .unwrap_or_else(style_plain);
    Line::from(Span::styled(present_line(&plain, max_width), style))
}

/// Find the first forbidden color SGR sequence in `text`, if any.
fn find_color_sgr(text: &str) -> Option<String> {
    let bytes = text.as_bytes();
    let mut i = 0;
    while i < bytes.len() {
        if bytes[i] == 0x1b && i + 1 < bytes.len() && bytes[i + 1] == b'[' {
            let start = i;
            i += 2;
            let params_at = i;
            while i < bytes.len() {
                let b = bytes[i];
                if b.is_ascii_alphabetic() || b == b'~' {
                    let cmd = b;
                    let params = &text[params_at..i];
                    i += 1;
                    if cmd == b'm' && sgr_params_contain_color(params) {
                        return Some(text[start..i].to_string());
                    }
                    break;
                }
                i += 1;
            }
        } else {
            i += 1;
        }
    }
    None
}

fn sgr_params_contain_color(params: &str) -> bool {
    if params.is_empty() || params.chars().all(|c| c == ';') {
        return false; // ESC[m / empty segments == reset
    }
    for raw in params.split(';').filter(|p| !p.is_empty()) {
        let code: u32 = match raw.parse() {
            Ok(n) => n,
            Err(_) => return true, // unparseable: treat as unsafe
        };
        match code {
            // reset / mono intensity / underline / reverse and their offs,
            // including resets to default fg/bg/underline color.
            0 | 1 | 2 | 4 | 7 | 22 | 24 | 27 | 39 | 49 | 59 => {}
            // classic/bright fg/bg and extended color selectors
            30..=38 | 40..=48 | 58 | 90..=107 => return true,
            // italic / blink / hidden / strike etc. are outside the mono set
            _ => return true,
        }
    }
    false
}

#[cfg(test)]
static NO_TITLES: BTreeMap<String, String> = BTreeMap::new();

#[cfg(test)]
mod tests {
    use super::*;
    use crate::ui::tier;
    use ratatui_core::backend::TestBackend;
    use ratatui_core::terminal::Terminal;

    fn plain(line: &Line<'_>) -> String {
        line.spans
            .iter()
            .map(|s| s.content.as_ref())
            .collect::<String>()
    }

    const fn verb(key: &'static str, label: &'static str, shed: u8) -> VerbEntry<'static> {
        VerbEntry { key, label, shed }
    }

    /// A started row's board bar: open · four status verbs · help.
    const STARTED_BAR: &[VerbEntry<'static>] = &[
        verb("enter", "open", 0),
        verb("d", "done", 1),
        verb("n", "next", 1),
        verb("o", "inbox", 1),
        verb("b", "block", 1),
        verb("?", "help", 0),
    ];

    #[test]
    fn a_narrow_verb_bar_drops_whole_entries_rightmost_first_and_keeps_essentials() {
        let bar = |budget: usize, width: u16| {
            let (line, hits) = paint_verb_bar(STARTED_BAR, budget, width, true);
            let indices: Vec<usize> = hits.iter().map(|(index, _, _)| *index).collect();
            (plain(&line), indices)
        };
        assert_eq!(
            bar(7, 120).0,
            " enter open · ctrl+d done · ctrl+n next · ctrl+o inbox · ctrl+b block · ? help"
        );
        // The compact budget sheds `block`, not `? help`.
        assert_eq!(
            bar(5, 120),
            (
                " enter open · ctrl+d done · ctrl+n next · ctrl+o inbox · ? help".to_string(),
                vec![0, 1, 2, 3, 5]
            )
        );
        // Hits keep the declared index, so a click on `? help` still opens Help.
        assert_eq!(
            bar(7, 40),
            (
                " enter open · ctrl+d done · ? help".to_string(),
                vec![0, 1, 5]
            )
        );
        let (_, hits) = paint_verb_bar(STARTED_BAR, 7, 40, true);
        assert_eq!(hits.last(), Some(&(5, 28, 6)));
    }

    #[test]
    fn commands_sits_before_help_stays_through_sheds_and_drops_first_when_essentials_overflow() {
        const BAR: &[VerbEntry<'static>] = &[
            verb("enter", "open", 0),
            verb("d", "done", 1),
            verb("n", "next", 1),
            verb("o", "inbox", 1),
            verb("b", "block", 1),
            COMMANDS_VERB,
            verb("?", "help", 0),
        ];
        let bar = |budget: usize, width: u16| plain(&paint_verb_bar(BAR, budget, width, true).0);
        assert_eq!(
            bar(7, 120),
            " enter open · ctrl+d done · ctrl+n next · ctrl+o inbox · ctrl+b block · : commands · ? help"
        );
        // The compact budget and a narrow row shed status verbs, never `: commands`.
        assert_eq!(
            bar(5, 120),
            " enter open · ctrl+d done · ctrl+n next · : commands · ? help"
        );
        assert_eq!(bar(7, 33), " enter open · : commands · ? help");
        // Below the essentials: `: commands` goes before `? help`, then the separators.
        assert_eq!(bar(7, 32), " enter open · ? help");
        assert_eq!(bar(7, 19), "enter open ? help");
        assert_eq!(bar(7, 16), "enter open");
        // A seat shed only to make room for `: commands` comes back once it goes: the armed
        // undo bar on a group header keeps `← fold` at 44 columns.
        const HEADER: &[VerbEntry<'static>] = &[
            verb("u", "undo", 0),
            verb("enter", "open", 0),
            verb("←", "fold", 1),
            verb("+", "add", 1),
            COMMANDS_VERB,
            verb("?", "help", 0),
        ];
        assert_eq!(
            plain(&paint_verb_bar(HEADER, 7, 44, true).0),
            " ctrl+u undo · enter open · ← fold · ? help"
        );
        // A click on `: commands` names its declared entry.
        let (_, hits) = paint_verb_bar(BAR, 7, 33, true);
        let indices: Vec<usize> = hits.iter().map(|(index, _, _)| *index).collect();
        assert_eq!(indices, vec![0, 5, 6]);
    }

    #[test]
    fn essentials_too_wide_for_their_row_shed_padding_then_trailing_entries_never_a_cut() {
        const EDIT: &[VerbEntry<'static>] = &[
            verb("shift+enter", "save", 0),
            verb("tab", "next", 1),
            verb("esc", "cancel", 0),
        ];
        let bar = |width: u16| plain(&paint_verb_bar(EDIT, 7, width, false).0);
        assert_eq!(bar(30), " shift+enter save · esc cancel");
        // Below the essentials: the padding and ` · ` go first.
        assert_eq!(bar(29), "shift+enter save esc cancel");
        assert_eq!(bar(27), "shift+enter save esc cancel");
        // Then trailing entries go whole; a label is never cut.
        assert_eq!(bar(26), "shift+enter save");
        assert_eq!(bar(15), "");
    }

    #[test]
    fn a_placeholder_drops_trailing_hints_whole() {
        let hints = "title…   !p project · !t thread · !a assignee · !b base · !d due";
        assert_eq!(fit_placeholder(hints, 64), hints);
        // The last hint goes first, whole.
        assert_eq!(
            fit_placeholder(hints, 63),
            "title…   !p project · !t thread · !a assignee · !b base"
        );
        // The 41-column quick-add line leaves 39 cells after its prompt glyph.
        assert_eq!(
            fit_placeholder(hints, 39),
            "title…   !p project · !t thread"
        );
        assert_eq!(fit_placeholder(hints, 19), "title…   !p project");
        assert_eq!(fit_placeholder("thread…", 40), "thread…");
    }

    #[test]
    fn a_card_legend_fits_inside_its_borders_with_a_blank_cell_before_the_right_one() {
        // `  ↑↓ move · enter run · esc close` is 33 cells; a 35-cell card holds it whole,
        // its last two cells a blank and the right border.
        let (line, hits) = modal_legend_line(PALETTE_FOOTER, 35);
        assert_eq!(plain(&line), "  ↑↓ move · enter run · esc close");
        assert_eq!(hits, vec![(0, 2, 7), (1, 12, 9), (2, 24, 9)]);
        // One cell narrower sheds `↑↓ move` whole.
        let (line, hits) = modal_legend_line(PALETTE_FOOTER, 34);
        assert_eq!(plain(&line), "  enter run · esc close");
        assert_eq!(hits, vec![(1, 2, 9), (2, 14, 9)]);
    }

    #[test]
    fn a_row_label_flows_dim_after_the_title_at_every_width_and_never_truncates() {
        fn row(title: &str, selected: bool) -> TaskRowPaint<'_> {
            TaskRowPaint {
                glyph: "○",
                identifier: Some("T3"),
                title,
                selected,
                marked: false,
                title_bold: false,
                dim: false,
            }
        }
        let texts = |lines: &[TaskRowLine]| -> Vec<String> {
            lines
                .iter()
                .map(|line| plain(&line.line).trim_end().to_string())
                .collect()
        };
        for width in [40, 60, 80, 120] {
            let geo = tier::resolve(width, 24);
            // A short title carries the label two cells after its last word, dim.
            let short = paint_labelled_task_row_lines(
                &row("Short title", true),
                &geo,
                0,
                false,
                Some("#release · tsk"),
            );
            assert_eq!(
                texts(&short),
                vec!["▸ ○ T3 Short title  #release · tsk"],
                "width {width}"
            );
            let label = short[0].line.spans.last().expect("label span");
            assert_eq!(label.content.as_ref(), "  #release · tsk");
            assert_eq!(label.style, style_dim());

            // A wrapped title keeps every cell, and the label is still painted in full.
            let long_title = "word ".repeat(20);
            let wrapped = paint_task_row_lines(&row(&long_title, true), &geo, 0, false);
            let labelled = paint_labelled_task_row_lines(
                &row(&long_title, true),
                &geo,
                0,
                false,
                Some("#release · herdr-file-viewer"),
            );
            let all = texts(&labelled).join("\n");
            assert!(!all.contains('…'), "width {width}: {all}");
            assert!(
                all.replace('\n', " ").contains("#release ·"),
                "width {width}: {all}"
            );
            for (index, line) in texts(&wrapped).iter().enumerate() {
                assert!(
                    texts(&labelled)[index].starts_with(line.as_str()),
                    "width {width}: a label never changes how the title wraps"
                );
            }
        }
        // A label that does not fit after the title's last line starts the next line at
        // the title's indent.
        let geo = tier::resolve(40, 24);
        let lines = paint_labelled_task_row_lines(
            &row("A title that fills the row now", false),
            &geo,
            0,
            false,
            Some("#release · atlas"),
        );
        assert_eq!(
            texts(&lines),
            vec![
                "  ○ T3 A title that fills the row now",
                "       #release · atlas"
            ]
        );

        // A label longer than the title room wraps like a title, every cell kept, each
        // line at the title's indent and inside the row.
        // 38 cells: one line at the row width, two at the title room.
        let label = "#release-candidate-x · herdr-viewer-ab";
        let lines =
            paint_labelled_task_row_lines(&row("Short title", false), &geo, 0, false, Some(label));
        let painted = texts(&lines);
        assert_eq!(painted[0], "  ○ T3 Short title");
        let tail: Vec<&str> = painted[1..].iter().map(|line| line.as_str()).collect();
        assert!(tail.len() > 1, "the label itself wraps: {painted:?}");
        for line in &tail {
            assert!(line.starts_with("       ") && !line[7..].starts_with(' '));
            assert!(display_width(line) <= 38, "inside the row: {line:?}");
        }
        assert_eq!(
            tail.iter()
                .map(|line| line.trim())
                .collect::<Vec<_>>()
                .join(" "),
            label,
            "the whole label survives"
        );
    }

    fn paint_to_buffer(line: Line<'static>, width: u16) -> Buffer {
        let backend = TestBackend::new(width, 1);
        let mut terminal = Terminal::new(backend).expect("test terminal");
        terminal
            .draw(|frame| {
                let area = frame.area();
                ratatui_core::widgets::Widget::render(&line, area, frame.buffer_mut());
            })
            .expect("draw");
        terminal.backend().buffer().clone()
    }

    #[test]
    fn narrow_selector_reserves_desk_and_projects_tabs() {
        let view = QueueView {
            sections: vec![],
            counts: crate::ui::queue::StatusCounts::default(),
            projects: vec![],
            group: GroupBy::None,
        };
        let model = QueueFrameModel {
            tasks: &[],
            project_titles: &NO_TITLES,
            project_title_edit: None,
            title_edit_path: None,
            view: &view,
            selection_id: None,
            marked_ids: BTreeSet::new(),
            nav: NavPaint {
                active: NavTab::ProjectBoard,
                slot2_label: "x".repeat(32),
                slot2_project: true,
                chip: None,
                layout: None,
            },
            surface: BoardSurface::Projects,
            thread_labels: false,
            show_project_meta: false,
            assignee_labels: true,
            messages_hidden: false,
            projects: &[],
            projects_index: false,
            projects_cursor: 0,
            search_query: "",
            search_pinned: false,
            summary: None,
            context: " projects".to_string(),
            has_update_notice: false,
            reserve_context: None,
            status_message: None,
            status_undo_offset: None,
            status_undo_width: None,
            verb_items: &[],
            now: SystemTime::UNIX_EPOCH,
            overlay: QueueOverlay::None,
            detail_open: None,
            row_reply: None,
            list_scroll: 0,
            follow_list: false,
            archived_collapsed: true,
            archived_header_selected: false,
            inbox_collapsed: false,
            inbox_header_selected: false,
            rows_dim: false,
            folded_groups: BTreeSet::new(),
        };
        let (line, hits) = paint_selector_row(&model, &tier::resolve(40, 24));
        let text = plain(&line);
        assert!(text.contains("desk"));
        assert!(text.contains("projects"));
        assert!(
            text.contains('▾'),
            "project tab must retain its chevron: {text}"
        );
        assert!(display_width(&text) <= 40);
        for (target, x, width) in hits {
            assert!(
                x.saturating_add(width) <= 40,
                "{target:?} overflows selector"
            );
        }
    }

    fn selector_model(active: NavTab) -> QueueFrameModel<'static> {
        static VIEW: std::sync::OnceLock<QueueView> = std::sync::OnceLock::new();
        let view = VIEW.get_or_init(|| QueueView {
            sections: vec![],
            counts: crate::ui::queue::StatusCounts::default(),
            projects: vec![],
            group: GroupBy::None,
        });
        QueueFrameModel {
            tasks: &[],
            project_titles: &NO_TITLES,
            project_title_edit: None,
            title_edit_path: None,
            view,
            selection_id: None,
            marked_ids: BTreeSet::new(),
            nav: NavPaint {
                active,
                slot2_label: "tsk".to_string(),
                slot2_project: true,
                chip: None,
                layout: None,
            },
            surface: BoardSurface::Desk,
            thread_labels: false,
            show_project_meta: false,
            assignee_labels: true,
            messages_hidden: false,
            projects: &[],
            projects_index: false,
            projects_cursor: 0,
            search_query: "",
            search_pinned: false,
            summary: None,
            context: " desk".to_string(),
            has_update_notice: false,
            reserve_context: None,
            status_message: None,
            status_undo_offset: None,
            status_undo_width: None,
            verb_items: &[],
            now: SystemTime::UNIX_EPOCH,
            overlay: QueueOverlay::None,
            detail_open: None,
            row_reply: None,
            list_scroll: 0,
            follow_list: false,
            archived_collapsed: true,
            archived_header_selected: false,
            inbox_collapsed: false,
            inbox_header_selected: false,
            rows_dim: false,
            folded_groups: BTreeSet::new(),
        }
    }

    #[test]
    fn active_tab_underlines_the_word_not_its_padding() {
        let (line, _) = paint_selector_row(&selector_model(NavTab::Desk), &tier::resolve(78, 24));
        let text = plain(&line);
        assert!(
            text.contains(" desk "),
            "padding around the word stays for hits: {text:?}"
        );
        let underlined: String = line
            .spans
            .iter()
            .filter(|span| span.style.add_modifier.contains(Modifier::UNDERLINED))
            .map(|span| span.content.as_ref())
            .collect();
        assert_eq!(underlined, "desk");
        for span in &line.spans {
            if span.content.as_ref().chars().all(|ch| ch == ' ') {
                assert!(
                    !span.style.add_modifier.contains(Modifier::UNDERLINED),
                    "padding must not be underlined: {span:?}"
                );
            }
        }
    }

    #[test]
    fn active_project_tab_underlines_the_name_not_the_chevron() {
        let (line, _) = paint_selector_row(
            &selector_model(NavTab::ProjectBoard),
            &tier::resolve(78, 24),
        );
        let text = plain(&line);
        assert!(
            text.contains('▾'),
            "project tab keeps its chevron: {text:?}"
        );
        let underlined: String = line
            .spans
            .iter()
            .filter(|span| span.style.add_modifier.contains(Modifier::UNDERLINED))
            .map(|span| span.content.as_ref())
            .collect();
        assert_eq!(underlined, "tsk");
        for span in &line.spans {
            if span.content.contains('▾') || span.content.contains('▸') {
                assert!(
                    !span.style.add_modifier.contains(Modifier::UNDERLINED),
                    "chevron must not be underlined: {span:?}"
                );
            }
            if span.content.as_ref().chars().all(|ch| ch == ' ') {
                assert!(
                    !span.style.add_modifier.contains(Modifier::UNDERLINED),
                    "space around the chevron must not be underlined: {span:?}"
                );
            }
        }
    }

    #[test]
    fn index_status_path_is_escaped_and_rows_carry_only_the_basename() {
        let unsafe_path = "/tmp/\u{1b}]52;clipboard\u{7}/repo".to_string();
        let projects = vec![
            ProjectRow {
                path: unsafe_path.clone(),
                needs_you: 0,
                in_motion: 0,
                on_deck: 1,
                done: 0,
                threads: Vec::new(),
                current: false,
            },
            ProjectRow {
                path: "/other/repo".into(),
                needs_you: 0,
                in_motion: 0,
                on_deck: 1,
                done: 0,
                threads: Vec::new(),
                current: false,
            },
        ];
        let view = QueueView {
            sections: vec![],
            counts: crate::ui::queue::StatusCounts::default(),
            projects: projects.clone(),
            group: GroupBy::None,
        };
        let model = QueueFrameModel {
            tasks: &[],
            project_titles: &NO_TITLES,
            project_title_edit: None,
            title_edit_path: None,
            view: &view,
            selection_id: None,
            marked_ids: BTreeSet::new(),
            nav: NavPaint {
                active: NavTab::Projects,
                slot2_label: "select project".into(),
                slot2_project: false,
                chip: None,
                layout: None,
            },
            surface: BoardSurface::Projects,
            thread_labels: false,
            show_project_meta: false,
            assignee_labels: true,
            messages_hidden: false,
            projects: &projects,
            projects_index: true,
            projects_cursor: 0,
            search_query: "",
            search_pinned: false,
            summary: None,
            context: " projects".to_string(),
            has_update_notice: false,
            reserve_context: None,
            status_message: None,
            status_undo_offset: None,
            status_undo_width: None,
            verb_items: &[],
            now: SystemTime::UNIX_EPOCH,
            overlay: QueueOverlay::None,
            detail_open: None,
            row_reply: None,
            list_scroll: 0,
            follow_list: false,
            archived_collapsed: true,
            archived_header_selected: false,
            inbox_collapsed: false,
            inbox_header_selected: false,
            rows_dim: false,
            folded_groups: BTreeSet::new(),
        };
        // The status row paints the selected path, escaped.
        let idle = idle_context(&model);
        let (line, _) = paint_status_line(None, None, None, &idle, 200, None);
        let text = plain(&line);
        assert!(text.contains("\\u{001b}]52;clipboard\\u{0007}"), "{text}");
        assert!(!text.contains('\u{1b}'));

        let mut update_model = model.clone();
        update_model.context = "v0.8.0 available, run tsk update".into();
        update_model.has_update_notice = true;
        assert_eq!(
            idle_context(&update_model),
            "v0.8.0 available, run tsk update"
        );

        // Rows never paint the path, and the basename stays clean at every width.
        for width in [40, 60, 79, 100, 120, 200] {
            let names = crate::scope::ProjectNames::untitled();
            let text = plain(&paint_project_row(&model, &names, 0, false, width).0);
            assert!(!text.contains("clipboard"), "{width}: {text}");
            assert!(!text.contains('\u{1b}'), "{width}: {text}");
            assert!(text.contains("repo"), "{width}: {text}");
        }
    }

    #[test]
    fn steps_start_two_rows_after_the_notes_block() {
        let layout = page_content_layout(1, 3, 0, 16);
        assert_eq!(layout.steps_start, 3);

        let layout = page_content_layout(5, 3, 0, 16);
        assert_eq!(layout.steps_start, 7);
    }

    #[test]
    fn the_paper_trail_follows_the_steps_after_one_blank_row() {
        let layout = page_content_layout(1, 3, 0, 16);
        assert_eq!((layout.trail_start, layout.total_rows), (8, 8));
        let layout = page_content_layout(1, 3, 4, 16);
        assert_eq!((layout.trail_start, layout.total_rows), (8, 13));
    }

    #[test]
    fn the_live_gutter_is_dim_and_the_title_beside_it_is_not() {
        let geo = tier::resolve(40, 24);
        let row = TaskRowPaint {
            glyph: "■",
            identifier: Some("T12"),
            title: "A title long enough to wrap onto continuation lines at forty columns",
            selected: false,
            marked: false,
            title_bold: false,
            dim: false,
        };
        let lines = paint_task_row_lines(&row, &geo, 0, true);
        assert!(lines.len() > 1);
        for line in &lines[1..] {
            let line = &line.line;
            assert!(plain(line).starts_with("    │   "), "{:?}", plain(line));
            let gutter = line.spans.iter().find(|span| span.content == "│").unwrap();
            assert!(gutter.style.add_modifier.contains(Modifier::DIM));
            let title = line.spans.last().unwrap();
            assert!(
                !title.style.add_modifier.contains(Modifier::DIM),
                "{title:?}"
            );
        }
    }

    #[test]
    fn task_titles_use_full_width_with_two_cells_at_right_edge() {
        let geo = tier::resolve(80, 24);
        let room = geo.row_width as usize - 8 - 2;
        let title = "X".repeat(room + 1);
        for selected in [false, true] {
            let row = TaskRowPaint {
                glyph: "○",
                identifier: Some("T28"),
                title: &title,
                selected,
                marked: false,
                title_bold: false,
                dim: false,
            };
            let lines = paint_task_row_lines(&row, &geo, 0, false);
            assert_eq!(lines.len(), 2);
            assert_eq!(plain(&lines[0].line).matches('X').count(), room);
            assert!(!plain(&lines[0].line).contains("public-launch"));
            assert!(lines
                .iter()
                .all(|line| line.line.width() <= geo.row_width as usize - 2));
        }
    }

    #[test]
    fn rendered_lines_are_display_width_bounded_for_standard_and_compact_budgets() {
        for (width, height) in [(80, 24), (120, 30), (77, 24), (48, 18), (40, 10), (1, 1)] {
            let geo = tier::resolve(width, height);
            for title in [
                "".to_string(),
                "ok".into(),
                "a title with spaces".into(),
                "很长的标题需要换行处理".repeat(3),
                "x".repeat(200),
                "safe\u{1b}]52;clipboard\u{7}payload".into(),
            ] {
                for selected in [false, true] {
                    let row = TaskRowPaint {
                        glyph: "◓",
                        identifier: None,
                        title: &title,
                        selected,
                        marked: false,
                        title_bold: selected,
                        dim: false,
                    };
                    for line in paint_task_row_lines(&row, &geo, 0, false) {
                        assert!(
                            line.line.width() <= geo.row_width as usize,
                            "{width}x{height} overflow"
                        );
                    }
                    assert!(
                        paint_bounded_line(&title, geo.row_width, style_bold()).width()
                            <= geo.row_width as usize
                    );
                }
            }
        }
    }

    #[test]
    fn task_identifier_is_dimmed_without_underline() {
        let geo = tier::resolve(80, 24);
        let line = paint_task_row(
            &TaskRowPaint {
                glyph: "○",
                identifier: Some("T30"),
                title: "copy this",
                selected: false,
                marked: false,
                title_bold: false,
                dim: false,
            },
            &geo,
        );
        let identifier = line
            .spans
            .iter()
            .find(|span| span.content.as_ref() == "T30")
            .expect("identifier span");
        assert!(identifier.style.add_modifier.contains(Modifier::DIM));
        assert!(!identifier.style.add_modifier.contains(Modifier::UNDERLINED));

        let selected = paint_task_row(
            &TaskRowPaint {
                glyph: "○",
                identifier: Some("T30"),
                title: "copy this",
                selected: true,
                marked: false,
                title_bold: false,
                dim: false,
            },
            &geo,
        );
        let identifier = selected
            .spans
            .iter()
            .find(|span| span.content.as_ref() == "T30")
            .expect("selected identifier span");
        assert!(identifier.style.add_modifier.contains(Modifier::DIM));
        assert!(!identifier.style.add_modifier.contains(Modifier::REVERSED));
        assert!(!identifier.style.add_modifier.contains(Modifier::UNDERLINED));
    }

    #[test]
    fn frame_escape_scan_finds_no_sgr_color_codes_only_bold_dim_underline_reverse() {
        // Scanner accepts mono SGR and rejects color SGR.
        assert_no_color_sgr("plain text");
        assert_no_color_sgr("\u{1b}[1mbold\u{1b}[0m \u{1b}[2mdim\u{1b}[0m");
        assert_no_color_sgr("\u{1b}[4munder\u{1b}[0m \u{1b}[7mrev\u{1b}[0m");
        assert_no_color_sgr("\u{1b}[1;2;4;7mcombo\u{1b}[22;24;27m");
        // Backend cleanup resets default fg, bg, and underline color after mono styles.
        assert_no_color_sgr("\u{1b}[1mbold\u{1b}[22m\u{1b}[2mdim\u{1b}[39m\u{1b}[49m\u{1b}[59m");

        let color_samples = [
            "\u{1b}[31mred\u{1b}[0m",
            "\u{1b}[42mgreen-bg\u{1b}[0m",
            "\u{1b}[38;5;196m256\u{1b}[0m",
            "\u{1b}[48;2;1;2;3mrgb-bg\u{1b}[0m",
            "\u{1b}[91mbright\u{1b}[0m",
            "\u{1b}[3mitalic-not-mono\u{1b}[0m",
        ];
        for sample in color_samples {
            assert!(
                find_color_sgr(sample).is_some(),
                "scanner must reject color/non-mono SGR in {sample:?}"
            );
        }

        // Painted rows use only mono modifiers and leave colors reset.
        let geo = tier::resolve(80, 24);
        let variants = [
            TaskRowPaint {
                glyph: "○",
                identifier: None,
                title: "plain row",
                selected: false,
                marked: false,
                title_bold: false,
                dim: false,
            },
            TaskRowPaint {
                glyph: "▲",
                identifier: None,
                title: "bold title",
                selected: false,
                marked: false,
                title_bold: true,
                dim: false,
            },
            TaskRowPaint {
                glyph: "◓",
                identifier: None,
                title: "selected row",
                selected: true,
                marked: false,
                title_bold: false,
                dim: false,
            },
        ];

        for row in variants {
            let line = paint_task_row(&row, &geo);
            for span in &line.spans {
                assert!(
                    span.style.fg.is_none(),
                    "span fg must be unset, got {:?}",
                    span.style.fg
                );
                assert!(
                    span.style.bg.is_none(),
                    "span bg must be unset, got {:?}",
                    span.style.bg
                );
                let extra = span.style.add_modifier.difference(MONO_MODIFIERS);
                assert!(extra.is_empty(), "span has non-mono modifiers {extra:?}");
            }

            let buffer = paint_to_buffer(line, geo.row_width);
            assert_buffer_mono(&buffer);

            // Bounded lines with each mono style also stay color-free.
            for style in [
                style_plain(),
                style_bold(),
                style_dim(),
                style_underline(),
                style_reverse(),
                style_reverse_dim(),
                style_reverse_bold(),
            ] {
                let bounded = paint_bounded_line("chrome · label", geo.row_width, style);
                let buf = paint_to_buffer(bounded, geo.row_width);
                assert_buffer_mono(&buf);
            }
        }

        // strip_color must erase an incoming colored style.
        let cleaned = strip_color(
            Style::default()
                .fg(Color::Red)
                .bg(Color::Blue)
                .add_modifier(Modifier::BOLD | Modifier::ITALIC),
        );
        assert!(cleaned.fg.is_none());
        assert!(cleaned.bg.is_none());
        assert_eq!(cleaned.add_modifier, Modifier::BOLD);
    }
}
