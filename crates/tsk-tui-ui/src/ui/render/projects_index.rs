//! Projects index columns, project/rail rows, and section/group headers.

use std::path::Path;

use ratatui_core::style::Style;
use ratatui_core::text::{Line, Span};

use crate::domain::Task;
use crate::ui::queue::{QueueSection, SectionKind};
use crate::ui::{display_width, present_line};

use super::primitives::{bound_line, paint_bounded_line};
use super::row::{RowLayout, TaskRowLine};
use super::types::{BoardSurface, QueueFrameModel};
use super::{style_bold, style_dim, style_plain};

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
    /// Column `(x, width)` of the machines each project is on, on a board linked to others and
    /// as wide as the threads column takes.
    pub envs: Option<(usize, usize)>,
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
        envs: None,
        threads: threads.map(|(_, x, w)| (x, w)),
        needs_end,
        motion_end,
        on_deck_end,
        done_end,
        done_visible,
        labels,
    }
}

/// [`index_columns`], with half of the threads column for the machines when `envs`.
fn index_columns_with(width: usize, envs: bool) -> IndexColumns {
    let mut columns = index_columns(width);
    if let Some((x, room)) = columns.threads.filter(|_| envs) {
        let envs_w = room.saturating_sub(INDEX_GAP) / 2;
        let taken = envs_w + INDEX_GAP;
        columns.envs = Some((x, envs_w));
        columns.threads = Some((x + taken, room.saturating_sub(taken)));
    }
    columns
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
pub(super) fn paint_index_header(width: u16, envs: bool) -> Line<'static> {
    let columns = index_columns_with(width as usize, envs);
    let mut spans = Vec::new();
    let mut x = 0;
    place_span(
        &mut spans,
        &mut x,
        columns.name_x,
        "PROJECT".to_string(),
        style_dim(),
    );
    if let Some((envs_x, _)) = columns.envs {
        let label = "ENVIRONMENTS".to_string();
        place_span(&mut spans, &mut x, envs_x, label, style_dim());
    }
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
/// project), the wide-width thread column, and the right-aligned open-work counts. `envs`: the index has
/// a column for machines.
pub(super) fn paint_project_row(
    model: &QueueFrameModel<'_>,
    names: &crate::scope::ProjectNames<'_>,
    index: usize,
    selected: bool,
    width: u16,
    envs: bool,
) -> (Line<'static>, Option<u16>) {
    let Some(row) = model.projects.get(index) else {
        return (paint_bounded_line("", width, style_plain()), None);
    };
    let columns = index_columns_with(width as usize, envs);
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
    if let Some((envs_x, envs_w)) = columns.envs {
        if let Some(cell) = model.env.project_cell(&row.path, envs_w) {
            place_span(&mut spans, &mut x, envs_x, cell, style_dim());
        }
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
pub(super) fn paint_rail_row_lines(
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
pub(super) struct RailRowLayout<'t> {
    prefix: String,
    prefix_cells: usize,
    identifier_width: usize,
    identifier_gap: usize,
    continuation_indent: usize,
    layout: RowLayout<'t>,
}

impl RailRowLayout<'_> {
    pub(super) fn row_count(&self) -> usize {
        self.layout.row_count()
    }
}

#[allow(clippy::too_many_arguments)]
pub(super) fn rail_row_layout<'t>(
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
pub(super) fn paint_group_header(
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

pub(super) fn paint_section_header(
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

pub(super) fn section_title(section: &QueueSection, surface: BoardSurface) -> String {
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

/// The one row of a Home without a board: nothing can be done there but leave.
pub(super) fn paint_closed_hint(width: u16) -> Line<'static> {
    let spans = vec![
        Span::styled("    no board to show here — ".to_string(), style_dim()),
        Span::styled("shift+H".to_string(), style_bold()),
        Span::styled(" switch Home".to_string(), style_dim()),
    ];
    bound_line(Line::from(spans), width as usize)
}

pub(super) fn paint_empty_hint(width: u16) -> Line<'static> {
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

pub(super) fn paint_rule_row(width: u16) -> Line<'static> {
    let rule = "─".repeat(width as usize);
    Line::from(Span::styled(rule, style_dim()))
}
