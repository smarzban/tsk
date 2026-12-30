//! Selector tab row, header controls, and adaptive verb bar fitting.

use ratatui_core::style::Style;
use ratatui_core::text::{Line, Span};

use crate::ui::queue::NavTab;
use crate::ui::tier::TierGeometry;
use crate::ui::{display_width, present_line};

use super::overlays::wrapped_rows;
use super::primitives::bound_line;
use super::types::{QueueFrameModel, QueueHitTarget, VerbEntry, COMMANDS_VERB, OPEN_ARTIFACT_VERB};
use super::{style_bold, style_dim, style_heading, style_plain};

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
pub(super) fn selector_chip_wraps(model: &QueueFrameModel<'_>, width: u16) -> bool {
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

/// The header's controls, left to right: group, sort, the destination chip (filter or
/// View), and the Home where there are several. `compact` spells the layout pair by key (`g:thread ▾ s:recent ▾`). `idle` keeps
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
    // Last, so it is the last to go: whose board this is has to be seen.
    if let Some(home) = model.nav.home.as_ref() {
        controls.push((
            QueueHitTarget::NavHome,
            format!(" {} \u{25be} ", home.label),
        ));
    }
    controls
}

/// The first of the header's spellings that fits `room` cells, in order: every control in
/// full words, every control keyed, then only the non-default controls in full words and
/// keyed. Defaults always drop before anything that says something. When nothing fits,
/// the keyed non-default set is returned and the painter drops its leading controls, so
/// the filter goes last.
pub(super) fn fitted_controls(
    model: &QueueFrameModel<'_>,
    room: usize,
) -> Vec<(QueueHitTarget, String)> {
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

pub(super) fn controls_width(controls: &[(QueueHitTarget, String)]) -> usize {
    controls
        .iter()
        .map(|(_, text)| display_width(text))
        .sum::<usize>()
        + controls.len().saturating_sub(1)
}

/// Paint `controls` right-aligned after `left_width` cells already used, pushing hits.
/// When they do not all fit, the leading controls (the layout indicator) drop first;
/// the chip is clipped only when it alone exceeds the row.
pub(super) fn push_selector_controls(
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
pub(super) fn paint_selector_row(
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
pub(super) fn selector_chip_rows(
    model: &QueueFrameModel<'_>,
    width: u16,
) -> Vec<Vec<(QueueHitTarget, String)>> {
    let width_cells = width as usize;
    let mut controls = selector_controls(model, width);
    // Too narrow for both, neither the filter nor the Home is left out: each has its row.
    let home = controls.pop_if(|(target, _)| *target == QueueHitTarget::NavHome);
    if let Some(home) = home {
        let with_home = controls_width(&controls) + 1 + display_width(&home.1);
        if controls.is_empty() || with_home <= width_cells {
            controls.push(home);
            return vec![controls];
        }
        let mut rows = vec![vec![home]];
        rows.extend(control_rows(model, controls, width_cells));
        return rows;
    }
    control_rows(model, controls, width_cells)
}

/// The rows of `controls`, which have no Home among them.
fn control_rows(
    model: &QueueFrameModel<'_>,
    mut controls: Vec<(QueueHitTarget, String)>,
    width_cells: usize,
) -> Vec<Vec<(QueueHitTarget, String)>> {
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
pub(super) fn paint_selector_chip(model: &QueueFrameModel<'_>, width: u16) -> Vec<ControlRow> {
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
pub(super) fn paint_verb_bar(
    entries: &[VerbEntry<'_>],
    budget: usize,
    width: u16,
    prefix: bool,
) -> (Line<'static>, Vec<(usize, u16, u16)>) {
    let keys: Vec<String> = entries
        .iter()
        .map(|entry| {
            if prefix && *entry != OPEN_ARTIFACT_VERB && mutating_verb_key(entry.key) {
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
pub(super) const VERB_SEPARATOR: &str = " · ";
const VERB_SEPARATOR_TIGHT: &str = " ";

/// Which entries a footer row paints, and how tightly. Entries are whole or absent, never cut.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(super) struct FittedVerbs {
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
pub(super) fn fit_verbs(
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
pub(super) fn paint_fitted_verbs(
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
