//! List row representation, viewport row painting, and peek/reply line builders.

use std::sync::Arc;
use std::time::SystemTime;

use ratatui_core::layout::Rect;
use ratatui_core::style::Style;
use ratatui_core::terminal::Frame;
use ratatui_core::text::{Line, Span};
use uuid::Uuid;

use crate::domain::{HumanStatus, Task};
use crate::ui::display_width;
use crate::ui::queue::{HomeRow, SectionKind};
use crate::ui::tier::TierGeometry;

use super::all_rows::build_all_rows;
use super::list_build::{build_list_rows_inner, push_task_rows};
use super::primitives::{paint_bounded_line, put_line};
use super::row::{after_peek_lines, live_line, one_line, FrameLinks, TaskRowLine};
use super::types::{HomeFrame, QueueFrameModel, QueueHitMap, QueueHitTarget, RowReplyPaint};
use super::{check_glyph, style_bold, style_dim, style_plain};

pub(super) enum ListRow {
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
        home: Option<Uuid>,
        id: Uuid,
        line: Line<'static>,
    },
    /// One selectable projects index row (navigation, never a task). The selected
    /// marker is baked into the line.
    ProjectRow {
        home: Option<Uuid>,
        index: usize,
        line: Line<'static>,
    },
    /// Dim header row of the projects index's count columns.
    IndexHeader(Line<'static>),
    /// Whose the projects under it are, in the index of all Homes.
    HomeHeading(Line<'static>),
    Hint(Line<'static>),
    Task {
        /// Whose it is, in the list of all Homes.
        home: Option<Uuid>,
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
        home: Option<Uuid>,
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
    /// The task a task row (built or not) belongs to, and its Home in the list of all of them.
    fn task_id(&self) -> Option<(Option<Uuid>, Uuid)> {
        match self {
            ListRow::Task { home, id, .. } | ListRow::Unbuilt { home, id } => Some((*home, *id)),
            _ => None,
        }
    }

    pub(super) fn is_sticky_header(&self) -> bool {
        matches!(
            self,
            ListRow::Header(..) | ListRow::ArchivedHeader { .. } | ListRow::IndexHeader(_)
        )
    }
}

/// The first painted line of the task the pin belongs to: its `▸` title line. The pin is the
/// last line of a task's block (title, live line) or of the peek under it; any other row (a
/// header, a project row) is its own head.
pub(super) fn pinned_head(rows: &[ListRow], pin: Option<usize>) -> Option<usize> {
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
pub(super) fn sticky_header_at(rows: &[ListRow], scroll: usize) -> Option<usize> {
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
pub(super) fn header_chrome_rows(rows: &[ListRow], scroll: usize) -> usize {
    if sticky_header_at(rows, scroll).is_some() {
        2
    } else if rows.get(scroll).is_some_and(ListRow::is_sticky_header) {
        1
    } else {
        0
    }
}

pub(super) fn paint_list_row(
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
        ListRow::IndexHeader(line) | ListRow::HomeHeading(line) => {
            put_line(frame, surface, y, content_width, line);
        }
        ListRow::ProjectRow { home, index, line } => {
            put_line(frame, surface, y, content_width, line);
            if base_list_interactive {
                let index = *index;
                let target = home.map_or(QueueHitTarget::ProjectRow(index), |home| {
                    QueueHitTarget::HomeProject { home, index }
                });
                hits.push(target, Rect::new(0, y, content_width, 1));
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
        ListRow::GroupHeader { home, id, line } => {
            put_line(frame, surface, y, content_width, line);
            if base_list_interactive {
                let id = *id;
                let target = home.map_or(QueueHitTarget::GroupHeader(id), |home| {
                    QueueHitTarget::HomeGroupHeader(HomeRow { home, id })
                });
                hits.push(target, Rect::new(0, y, content_width, 1));
            }
        }
        ListRow::Hint(line) => put_line(frame, surface, y, content_width, line),
        ListRow::Task {
            home,
            id,
            line,
            identifier,
            content_x,
            content_width: copy_w,
        } => {
            put_line(frame, surface, y, content_width, line);
            if base_list_interactive {
                let id = *id;
                let (task, number) = match *home {
                    None => (QueueHitTarget::Task(id), QueueHitTarget::TaskNumber(id)),
                    Some(home) => {
                        let row = HomeRow { home, id };
                        (
                            QueueHitTarget::HomeTask(row),
                            QueueHitTarget::HomeTaskNumber(row),
                        )
                    }
                };
                hits.push(task, Rect::new(0, y, content_width, 1));
                if let Some((x, width)) = identifier {
                    hits.push(number, Rect::new(*x, y, *width, 1));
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
pub(super) fn live_line_rows(text: &str, row_width: u16) -> Vec<TaskRowLine> {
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
pub(super) fn live_line_row_count(text: &str, row_width: u16) -> usize {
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

pub(super) fn detail_lines_for_task(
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
pub(super) fn row_reply_rows(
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
        for (index, wrapped) in
            crate::ui::edit::wrap_text_lines(&crate::ui::terminal_text(text), room)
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
            crate::ui::terminal_text(row)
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
    let one_line = |text: &str| crate::ui::terminal_text(&one_line(text));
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
        lines.push(crate::ui::terminal_text(&live));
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
pub(super) type BuiltListRows = (
    Vec<ListRow>,
    Option<usize>,
    Option<usize>,
    Option<(usize, u16)>,
);

/// The project names of each Home on the list of all of them.
fn home_names<'a>(model: &QueueFrameModel<'a>) -> Vec<crate::scope::ProjectNames<'a>> {
    let homes = model.all.into_iter().flat_map(|all| &all.homes);
    homes
        .map(|home| crate::scope::ProjectNames::new(home.frame.project_titles))
        .collect()
}

/// Build the deferred task rows that overlap `range`, in place of their placeholders.
#[allow(clippy::too_many_arguments)]
pub(super) fn build_deferred_rows(
    model: &QueueFrameModel<'_>,
    links: &ListLinks,
    geo: &TierGeometry,
    rail: bool,
    rows: &mut [ListRow],
    deferred: &[DeferredTask],
    range: std::ops::Range<usize>,
) {
    if deferred.is_empty() || range.is_empty() {
        return;
    }
    let own = crate::scope::ProjectNames::new(model.project_titles);
    let homes = home_names(model);
    let reply_caret = std::cell::Cell::new(None);
    let first = deferred.partition_point(|task| task.start + task.count <= range.start);
    for task in deferred[first..]
        .iter()
        .take_while(|task| task.start < range.end)
    {
        let mut built = Vec::with_capacity(task.count);
        let mut push = |home: Option<HomeAt<'_>>, model, names, links| {
            let build = RowBuild {
                model,
                geo,
                rail,
                names,
                // Deferred rows are never peeked and never host the reply box.
                detail_target: None,
                reply_caret: &reply_caret,
                deferred: None,
                links,
                home,
            };
            push_task_rows(
                &build, task.id, &mut built, &mut None, &mut None, task.flags,
            );
        };
        match (task.home, model.all) {
            (Some(at), Some(all)) => {
                let home = &all.homes[at];
                let tag = HomeAt::of(home, at);
                home.scoped(|| push(Some(tag), &home.frame, &homes[at], &links.homes[at]));
            }
            _ => push(None, model, &own, &links.own),
        }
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
pub(super) fn full_list_build() -> bool {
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
pub(super) fn build_list_rows(
    model: &QueueFrameModel<'_>,
    links: &ListLinks,
    geo: &TierGeometry,
    rail: bool,
    deferred: Option<&std::cell::RefCell<Vec<DeferredTask>>>,
) -> BuiltListRows {
    let (mut out, mut anchor, selected, mut caret) = match model.all {
        Some(all) => build_all_rows(model, all, &links.homes, geo, rail, deferred),
        None => build_list_rows_inner(model, &links.own, geo, rail, deferred),
    };
    // A refresh can take the reply box's row off this list (unblocked or finished
    // elsewhere) while the box still owns input: keep the draft painted below the list,
    // under the task's own line, so it never edits out of sight.
    if let Some(reply) = model.row_reply.filter(|_| !rail) {
        // The Home whose board the reply is on, where the list has several.
        let on = model.all.and_then(|all| {
            let mut homes = all.homes.iter();
            homes.find(|home| home.frame.row_reply.is_some())
        });
        let of = (on.map(|home| home.home), reply.task);
        let painted = out
            .iter()
            .any(|row| matches!(row, ListRow::Task { .. }) && row.task_id() == Some(of));
        if !painted {
            out.push(ListRow::Blank);
            if let Some(task) = model.tasks.iter().find(|task| task.id == reply.task) {
                let label = format!(
                    "  {} {}  · not on this list",
                    task.board_identifier().unwrap_or_default(),
                    crate::ui::terminal_text(&task.title.replace(['\n', '\r'], " "))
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
pub(super) struct RowFlags {
    pub(super) thread_label: bool,
    pub(super) dim: bool,
    pub(super) project_label: bool,
    pub(super) in_group: bool,
}

/// A task whose rows were counted but not built, so the painter builds only the ones it shows.
#[derive(Debug, Clone, Copy)]
pub(super) struct DeferredTask {
    pub(super) start: usize,
    pub(super) count: usize,
    pub(super) id: Uuid,
    pub(super) flags: RowFlags,
    /// Whose it is, by the place of that Home in the list of all of them.
    pub(super) home: Option<usize>,
}

/// What every task row of one list build shares.
pub(super) struct RowBuild<'m, 'a> {
    pub(super) model: &'m QueueFrameModel<'a>,
    pub(super) geo: &'m TierGeometry,
    pub(super) rail: bool,
    pub(super) names: &'m crate::scope::ProjectNames<'a>,
    pub(super) detail_target: Option<Uuid>,
    pub(super) reply_caret: &'m std::cell::Cell<Option<(usize, u16)>>,
    /// When set, rows that are not peeked or replying are counted and deferred here.
    pub(super) deferred: Option<&'m std::cell::RefCell<Vec<DeferredTask>>>,
    pub(super) links: &'m FrameLinks,
    /// The Home whose rows these are, in the list of all of them.
    pub(super) home: Option<HomeAt<'m>>,
}

/// A Home of the list of all of them.
#[derive(Debug, Clone, Copy)]
pub(super) struct HomeAt<'m> {
    pub(super) home: Uuid,
    pub(super) name: &'m str,
    /// Its place among them.
    pub(super) at: usize,
}

impl<'m> HomeAt<'m> {
    pub(super) fn of(home: &'m HomeFrame<'_>, at: usize) -> Self {
        Self {
            home: home.home,
            name: home.name,
            at,
        }
    }

    /// `label` with that Home at its end, where a narrow row has the title before it.
    pub(super) fn label(&self, label: String) -> String {
        match label.is_empty() {
            // Else it would read as the last word of the title.
            true => format!("· {}", self.name),
            false => format!("{label} · {}", self.name),
        }
    }
}

/// [`FrameLinks`] of the board, or of each Home in the list of all of them.
pub(super) struct ListLinks {
    own: FrameLinks,
    homes: Vec<FrameLinks>,
}

impl ListLinks {
    pub(super) fn build(model: &QueueFrameModel<'_>) -> Self {
        let homes = model.all.into_iter().flat_map(|all| &all.homes);
        Self {
            own: FrameLinks::build(model.tasks),
            homes: homes
                .map(|home| FrameLinks::build(home.frame.tasks))
                .collect(),
        }
    }
}
