//! Task-page block, review, and paper-trail row formatters.

use crate::ui::edit::{wrap_text_lines, wrapped_edit_rows};
use crate::ui::render;
use crate::ui::terminal_text;

use super::super::model::{BoardForm, BoardInputMode, BoardModel};

/// The PAPER TRAIL section after the steps, all dim: its `PAPER TRAIL · N ▸` heading, and while
/// it is expanded (`▾`) every entry, newest first, with closed records expandable in place. Also
/// returns each stop's row, counted from the section's first row.
pub(super) fn trail_page_rows(
    model: &BoardModel,
    form: &BoardForm,
    task: &crate::domain::Task,
    width: usize,
) -> (
    Vec<render::BlockPageRow>,
    Vec<(crate::ui::board::BlockTarget, usize)>,
) {
    use crate::ui::board::BlockTarget;
    use render::{BlockPageRow, BlockRowKind, QueueHitTarget};

    let width = width.max(8);
    let now = model.now();
    let entries = crate::activity::paper_trail(task);
    if entries.is_empty() {
        return (Vec::new(), Vec::new());
    }
    let expanded = form.block.trail_expanded;
    // Selection belongs to the page form; another seat's form never paints it.
    let selected = model.block_target().filter(|_| {
        model
            .form
            .as_ref()
            .is_some_and(|own| std::ptr::eq(own, form))
    });
    let mut rows: Vec<BlockPageRow> = Vec::new();
    let mut stops = vec![(BlockTarget::TrailHeading, 0)];
    let push = |rows: &mut Vec<BlockPageRow>,
                lead: &str,
                text: &str,
                selected: bool,
                target: Option<QueueHitTarget>| {
        for (index, text) in beside_lead(lead, 0, text, width).into_iter().enumerate() {
            rows.push(BlockPageRow {
                text,
                kind: BlockRowKind::Dim,
                selected: index == 0 && selected,
                target,
            });
        }
    };
    push(
        &mut rows,
        "",
        &format!(
            "PAPER TRAIL · {} {}",
            entries.len(),
            if expanded { "▾" } else { "▸" }
        ),
        selected == Some(BlockTarget::TrailHeading),
        Some(QueueHitTarget::TrailHeading),
    );
    if !expanded {
        return (rows, stops);
    }
    for entry in &entries {
        let line = entry.line(now);
        let Some(index) = entry.record else {
            push(&mut rows, "", &line, false, None);
            continue;
        };
        let stop = BlockTarget::Trail(index);
        let open = form.block.trail_open.contains(&index);
        stops.push((stop, rows.len()));
        push(
            &mut rows,
            "",
            &format!("{line} {}", if open { "▾" } else { "▸" }),
            selected == Some(stop),
            Some(QueueHitTarget::TrailRecord(index)),
        );
        if open {
            if let Some(block) = task.past_blocks.get(index) {
                for detail in crate::activity::record_lines(block, now) {
                    push(
                        &mut rows,
                        &format!("  {}", detail.lead),
                        &detail.text,
                        false,
                        Some(QueueHitTarget::TrailRecord(index)),
                    );
                }
            }
        }
    }
    (rows, stops)
}

/// `text` wrapped beside `lead`, the lead padded to `column` cells (at least its own width) and
/// continuations aligned under the text. A lead that would leave the text fewer than a dozen
/// columns takes its own rows instead, and the text continues under it at a small indent.
fn beside_lead(lead: &str, column: usize, text: &str, width: usize) -> Vec<String> {
    const MIN_TEXT: usize = 12;
    let lead = terminal_text(lead);
    let text = terminal_text(text);
    let column = column.max(render::display_width(&lead));
    if lead.trim().is_empty() || width.saturating_sub(column) >= MIN_TEXT {
        let pad = " ".repeat(column - render::display_width(&lead));
        return wrap_text_lines(&text, width.saturating_sub(column).max(1))
            .into_iter()
            .enumerate()
            .map(|(index, row)| {
                if index == 0 {
                    format!("{lead}{pad}{}", row)
                } else {
                    format!("{}{}", " ".repeat(column), row)
                }
            })
            .collect();
    }
    let margin = lead.len() - lead.trim_start().len();
    let indent = (margin + 2).min(width / 4);
    wrap_text_lines(lead.trim(), width.saturating_sub(margin).max(1))
        .into_iter()
        .map(|part| format!("{}{}", " ".repeat(margin), part))
        .chain(
            wrap_text_lines(&text, width.saturating_sub(indent).max(1))
                .into_iter()
                .map(|part| format!("{}{}", " ".repeat(indent), part)),
        )
        .collect()
}

/// The BLOCKED or REVIEW section's rows, each ring stop's row, and the reply box caret.
type BlockPageRows = (
    Vec<render::BlockPageRow>,
    Vec<(crate::ui::board::BlockTarget, usize)>,
    Option<(usize, u16)>,
);

/// Gap between the thread's `name · age` column and the reply text.
const THREAD_GAP: usize = 3;

/// The BLOCKED section of a blocked task's page or the REVIEW section of a task in review: the
/// top line (the row's live line), the body (why and needs, or done and next) as plain text, the
/// numbered options or the checks, the thread with the reply box when open, then the dim action
/// line and the closing rule. Also returns each ring stop's row and the reply box caret. Every
/// text wraps at `width`.
pub(super) fn block_page_rows(
    model: &BoardModel,
    form: &BoardForm,
    task: &crate::domain::Task,
    width: usize,
) -> BlockPageRows {
    use crate::ui::board::BlockTarget;
    use render::{BlockPageRow, BlockRowKind};

    let Some(block) = task.block.as_ref() else {
        return (Vec::new(), Vec::new(), None);
    };
    let width = width.max(8);
    let now = model.now();
    // Selection belongs to the page form; another seat's form never paints it.
    let own = model
        .form
        .as_ref()
        .is_some_and(|own| std::ptr::eq(own, form));
    let selected = model.block_target().filter(|_| own);
    let mut rows: Vec<BlockPageRow> = Vec::new();
    let mut stops = Vec::new();
    let row = |text: String, kind: BlockRowKind, selected: bool| BlockPageRow {
        text,
        kind,
        selected,
        target: None,
    };
    // A click on a check cycles it; on the `N passed` line it shows or folds them; on an
    // artifact it opens it.
    let click = |stop: Option<BlockTarget>| match stop {
        Some(BlockTarget::Check(index)) => Some(render::QueueHitTarget::PageCheck(index)),
        Some(BlockTarget::PassedFold) => Some(render::QueueHitTarget::PassedFold),
        Some(BlockTarget::Artifact(index)) => Some(render::QueueHitTarget::Artifact(index)),
        _ => None,
    };
    // `lead` pads to `column` on the first wrapped row; continuations align under the text.
    let mut push = |rows: &mut Vec<BlockPageRow>,
                    lead: &str,
                    column: usize,
                    text: &str,
                    kind: BlockRowKind,
                    stop: Option<BlockTarget>| {
        if let Some(stop) = stop {
            stops.push((stop, rows.len()));
        }
        for (index, text) in beside_lead(lead, column, text, width)
            .into_iter()
            .enumerate()
        {
            rows.push(BlockPageRow {
                target: click(stop),
                ..row(text, kind, index == 0 && stop.is_some() && stop == selected)
            });
        }
    };
    let blank =
        |rows: &mut Vec<BlockPageRow>| rows.push(row(String::new(), BlockRowKind::Plain, false));

    let review = block.is_review();
    let top = render::status_line(task, model.snapshot.tasks(), now)
        .unwrap_or_else(|| if review { "needs review" } else { "blocked" }.to_string());
    push(
        &mut rows,
        "",
        0,
        &top,
        BlockRowKind::Bold,
        Some(BlockTarget::Heading),
    );
    let body: Vec<&str> = if review {
        [block.done.as_deref(), block.next.as_deref()]
    } else {
        [block.why.as_deref(), block.needs.as_deref()]
    }
    .into_iter()
    .flatten()
    .collect();
    if !body.is_empty() {
        blank(&mut rows);
        for text in body {
            push(&mut rows, "", 0, text, BlockRowKind::Plain, None);
        }
    }
    let (in_round, _) = crate::ui::board::block::artifact_places(task);
    if !in_round.is_empty() {
        blank(&mut rows);
        push(&mut rows, "", 0, "Artifacts", BlockRowKind::Dim, None);
        for index in in_round {
            push(
                &mut rows,
                " ◆ ",
                0,
                &artifact_text(&task.artifacts[index], now),
                BlockRowKind::Plain,
                Some(BlockTarget::Artifact(index)),
            );
        }
    }
    if review {
        let (shown, passed) =
            crate::ui::board::block::review_check_order(block, form.block.fold.as_ref());
        if !block.checks.is_empty() {
            blank(&mut rows);
            push(&mut rows, "", 0, "Check", BlockRowKind::Dim, None);
        }
        for index in shown {
            let check = &block.checks[index];
            push(
                &mut rows,
                &format!(" {} ", render::check_glyph(check.state)),
                0,
                &check.text,
                BlockRowKind::Plain,
                Some(BlockTarget::Check(index)),
            );
        }
        if !passed.is_empty() {
            let open = form.block.passed_open;
            push(
                &mut rows,
                " ",
                0,
                &format!("{} passed {}", passed.len(), if open { "▾" } else { "▸" }),
                BlockRowKind::Dim,
                Some(BlockTarget::PassedFold),
            );
            if open {
                for index in passed {
                    push(
                        &mut rows,
                        &format!("   {} ", render::check_glyph(block.checks[index].state)),
                        0,
                        &block.checks[index].text,
                        BlockRowKind::Dim,
                        Some(BlockTarget::Check(index)),
                    );
                }
            }
        }
    } else if !block.options.is_empty() {
        blank(&mut rows);
        for (index, option) in block.options.iter().enumerate() {
            push(
                &mut rows,
                &format!("{:>2}  ", index + 1),
                0,
                option,
                BlockRowKind::Plain,
                Some(BlockTarget::Option(index)),
            );
        }
    }

    // The thread: `name · age` in one column wide enough for every lead, the text beside it.
    // Your replies carry your `[board] me` name, as the paper trail does.
    let leads: Vec<String> = block
        .replies
        .iter()
        .map(|reply| {
            let mut lead = format!(
                "{} · {}",
                crate::domain::display_name(&reply.by),
                render::format_age(now, reply.at)
            );
            if reply.edited && !reply.deleted {
                lead.push_str(" · edited");
            }
            lead
        })
        .collect();
    let editor = form.block.reply.as_ref().filter(|_| own);
    let editor_lead = editor.map(|editor| {
        let owner = crate::domain::owner_name();
        if editor.edit.is_some() {
            format!("{owner} · edit")
        } else {
            owner
        }
    });
    let column = leads
        .iter()
        .chain(editor_lead.iter())
        .map(|lead| render::display_width(&terminal_text(lead)))
        .max()
        .unwrap_or(0)
        + THREAD_GAP;
    if !leads.is_empty() || editor.is_some() {
        blank(&mut rows);
    }
    for ((index, reply), lead) in block.replies.iter().enumerate().zip(&leads) {
        if reply.deleted {
            push(&mut rows, lead, column, "deleted", BlockRowKind::Dim, None);
        } else {
            push(
                &mut rows,
                lead,
                column,
                &reply.text,
                BlockRowKind::Plain,
                Some(BlockTarget::Reply(index)),
            );
        }
    }
    let mut caret = None;
    if let (Some(editor), Some(lead)) = (editor, editor_lead) {
        // Too narrow for the column: the name takes its own row and the draft follows under it.
        let beside = width.saturating_sub(column) >= THREAD_MIN_TEXT;
        let indent = if beside { column } else { 2 };
        let field_width = width.saturating_sub(indent).max(1);
        editor.width.set(field_width);
        let (draft_rows, cursor_row, cursor_col) = wrapped_edit_rows(&editor.buffer, field_width);
        if !beside {
            rows.push(row(lead.clone(), BlockRowKind::Bold, false));
        }
        let first = rows.len();
        // The empty draft's hint wraps at the draft's width too, never truncated.
        let shown: Vec<String> = if editor.buffer.value().is_empty() {
            wrap_text_lines(&editor.placeholder, field_width)
                .into_iter()
                .map(|row| row.into_owned())
                .collect()
        } else {
            draft_rows
        };
        for (index, text) in shown.iter().enumerate() {
            let lead = if index == 0 && beside {
                format!(
                    "{lead}{}",
                    " ".repeat(column - render::display_width(&lead))
                )
            } else {
                " ".repeat(indent)
            };
            rows.push(row(format!("{lead}{text}"), BlockRowKind::Bold, false));
        }
        if model.input_mode() == BoardInputMode::EditReply {
            caret = Some((
                first + cursor_row,
                u16::try_from(2 + indent + cursor_col).unwrap_or(u16::MAX),
            ));
        }
        if let Some(refusal) = editor.refusal.as_deref() {
            push(
                &mut rows,
                &" ".repeat(indent),
                0,
                refusal,
                BlockRowKind::Dim,
                None,
            );
        }
    }

    blank(&mut rows);
    let keys = section_action_keys(model, form, task, block, selected, own);
    for line in pack_keys(&keys, width) {
        rows.push(row(line, BlockRowKind::Dim, false));
    }
    rows.push(row(String::new(), BlockRowKind::Rule, false));
    blank(&mut rows);
    (rows, stops, caret)
}

/// One artifact's row text after its `◆`: `PR #42   https://…   @claude · 2m`, or the target
/// once when there is no label that says something else.
fn artifact_text(artifact: &crate::domain::Artifact, now: std::time::SystemTime) -> String {
    let what = match artifact.distinct_label() {
        Some(label) => format!("{label}   {}", artifact.target),
        None => artifact.target.clone(),
    };
    format!(
        "{what}   {} · {}",
        crate::activity::author(&artifact.by),
        render::format_age(now, artifact.at)
    )
}

/// The ARTIFACTS section: every artifact the open REVIEW section does not already show, under a
/// dim `ARTIFACTS · N` heading, then the closing rule. No rows when there is none to show. Also
/// returns each stop's row, counted from the section's first row.
pub(super) fn artifact_page_rows(
    model: &BoardModel,
    form: &BoardForm,
    task: &crate::domain::Task,
    width: usize,
) -> (
    Vec<render::BlockPageRow>,
    Vec<(crate::ui::board::BlockTarget, usize)>,
) {
    use crate::ui::board::BlockTarget;
    use render::{BlockPageRow, BlockRowKind, QueueHitTarget};

    let (_, indices) = crate::ui::board::block::artifact_places(task);
    if indices.is_empty() {
        return (Vec::new(), Vec::new());
    }
    let width = width.max(8);
    let now = model.now();
    // Selection belongs to the page form; another seat's form never paints it.
    let selected = model.block_target().filter(|_| {
        model
            .form
            .as_ref()
            .is_some_and(|own| std::ptr::eq(own, form))
    });
    let row = |text: String, kind: BlockRowKind| BlockPageRow {
        text,
        kind,
        selected: false,
        target: None,
    };
    let mut rows = vec![row(
        format!("ARTIFACTS · {}", indices.len()),
        BlockRowKind::Dim,
    )];
    let mut stops = Vec::new();
    for index in indices {
        let stop = BlockTarget::Artifact(index);
        stops.push((stop, rows.len()));
        let text = artifact_text(&task.artifacts[index], now);
        for (line, text) in beside_lead("◆ ", 0, &text, width).into_iter().enumerate() {
            rows.push(BlockPageRow {
                selected: line == 0 && selected == Some(stop),
                target: Some(QueueHitTarget::Artifact(index)),
                ..row(text, BlockRowKind::Plain)
            });
        }
    }
    rows.push(row(String::new(), BlockRowKind::Rule));
    rows.push(row(String::new(), BlockRowKind::Plain));
    (rows, stops)
}

/// Narrowest reply text worth keeping beside the thread's name column.
const THREAD_MIN_TEXT: usize = 12;

/// The section's action line: only keys that work right now. It follows the cursor (a check,
/// a step, the top line, your reply…) and gives way to the reply box's own keys while it is open.
fn section_action_keys(
    model: &BoardModel,
    form: &BoardForm,
    task: &crate::domain::Task,
    block: &crate::domain::Block,
    selected: Option<crate::ui::board::BlockTarget>,
    own: bool,
) -> Vec<String> {
    use crate::domain::OWNER;
    use crate::ui::board::BlockTarget;
    use crate::ui::queue::{block_wait, BlockWait};

    let review = block.is_review();
    if own && form.block.reply.is_some() {
        return super::super::chrome::reply_box_keys(review)
            .split(" · ")
            .map(str::to_string)
            .collect();
    }
    let mut keys: Vec<String> = Vec::new();
    if review {
        keys.push("tab next field".to_string());
    }
    let cursor = if !own {
        None
    } else if form.steps.cursor.is_some() {
        Some("enter check / uncheck")
    } else if form.steps.add_selected {
        Some("enter add step")
    } else {
        match selected {
            Some(BlockTarget::Heading) => Some("ctrl+e edit"),
            Some(BlockTarget::Option(_)) => Some("enter choose"),
            Some(BlockTarget::Check(_)) => Some("enter cycle check"),
            Some(BlockTarget::PassedFold) if form.block.passed_open => Some("enter hide passed"),
            Some(BlockTarget::PassedFold) => Some("enter show passed"),
            Some(BlockTarget::Reply(index))
                if block
                    .replies
                    .get(index)
                    .is_some_and(|reply| reply.by == OWNER) =>
            {
                Some("ctrl+e edit · ctrl+x delete")
            }
            Some(BlockTarget::Artifact(_)) => Some("o open"),
            Some(BlockTarget::TrailHeading) if form.block.trail_expanded => Some("enter collapse"),
            Some(BlockTarget::Trail(index)) if form.block.trail_open.contains(&index) => {
                Some("enter collapse")
            }
            Some(BlockTarget::TrailHeading | BlockTarget::Trail(_)) => Some("enter expand"),
            _ => None,
        }
    };
    keys.extend(
        cursor
            .into_iter()
            .flat_map(|keys| keys.split(" · "))
            .map(str::to_string),
    );
    if !review {
        match block.options.len() {
            0 => {}
            1 => keys.push("1 choose".to_string()),
            count => keys.push(format!("1-{} choose", count.min(9))),
        }
    }
    keys.push(if review { "r feedback" } else { "r reply" }.to_string());
    if review {
        if let Some(reviewer) = crate::ui::board::block::review_launch_agent(task) {
            keys.push(format!("ctrl+w launch @{reviewer}"));
        }
        keys.push("ctrl+s send back".to_string());
        keys.push("ctrl+d approve".to_string());
    } else if block_wait(task, model.snapshot.tasks()) == Some(BlockWait::You) {
        keys.push("ctrl+s reply and unblock".to_string());
    } else {
        keys.push("ctrl+b unblock".to_string());
    }
    keys.push("w waiting on".to_string());
    keys
}

/// Pack key legends into rows joined by ` · `, a new row where the next would not fit. A legend
/// wider than the row wraps on its own.
fn pack_keys(keys: &[String], width: usize) -> Vec<String> {
    let mut lines: Vec<String> = Vec::new();
    let mut line = String::new();
    for key in keys {
        let joined = if line.is_empty() {
            key.clone()
        } else {
            format!("{line} · {key}")
        };
        if render::display_width(&joined) <= width {
            line = joined;
            continue;
        }
        if !line.is_empty() {
            lines.push(std::mem::take(&mut line));
        }
        if render::display_width(key) <= width {
            line = key.clone();
        } else {
            lines.extend(
                wrap_text_lines(key, width.max(1))
                    .into_iter()
                    .map(|row| row.into_owned()),
            );
        }
    }
    if !line.is_empty() {
        lines.push(line);
    }
    lines
}
