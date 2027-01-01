//! Card and row-reply overlay view models.

use crate::dispatch::EligibleDispatch;
use crate::domain::TargetEnv;
use crate::ui::render::{self, CleanupCardLine, CleanupTitle, QueueOverlay};
use crate::ui::terminal_text;

use super::super::launch_card::LaunchPrompt;
use super::super::model::{
    closed_parts, BoardInputMode, BoardModel, CleanupPrompt, CleanupRow, CleanupRowState,
    CleanupRun, DispatchPrompt, RelaunchPrompt, StartAnywayPrompt,
};
use super::super::selector::OptionCard;
use super::super::sync_card::SyncPrompt;
use super::super::typed_card::TypedCard;

pub(super) fn home_dir() -> Option<String> {
    std::env::var("HOME").ok().filter(|home| !home.is_empty())
}

/// Show a path under the home directory as `~/…`.
pub(crate) fn tilde_path(path: &str, home: Option<&str>) -> String {
    let Some(home) = home.map(|home| home.trim_end_matches('/')) else {
        return path.to_string();
    };
    match path.strip_prefix(home) {
        Some("") => "~".to_string(),
        Some(rest) if rest.starts_with('/') && !home.is_empty() => format!("~{rest}"),
        _ => path.to_string(),
    }
}

/// A task the card left exactly as it was, after `T7  `.
fn unchanged_line(reason: &str) -> String {
    if reason.starts_with("merge failed") || reason.contains("queued") {
        format!("{reason} · unchanged")
    } else {
        format!("unchanged · {reason}")
    }
}

fn capitalized(text: &str) -> String {
    let mut chars = text.chars();
    match chars.next() {
        Some(first) => first.to_uppercase().chain(chars).collect(),
        None => String::new(),
    }
}

fn plain_title(text: String) -> CleanupTitle {
    CleanupTitle {
        full: text.clone(),
        short: text.clone(),
        bare: text,
        question: String::new(),
    }
}

/// How many tasks the card is about, for its `Done N tasks` title.
fn bulk_total(prompt: &CleanupPrompt, bulk: &super::super::BulkCleanup) -> usize {
    prompt.rows.len() + bulk.refused.len() + bulk.missing.len() + bulk.plain.len()
}

/// The card's rows that need no cleanup: no dispatch, worktree gone, can't inspect.
fn bulk_extra_lines(bulk: &super::super::BulkCleanup, lines: &mut Vec<CleanupCardLine>) {
    for (_, identifier, reason) in &bulk.refused {
        lines.push(CleanupCardLine::Field {
            label: identifier.clone(),
            value: format!("can't inspect: {reason}"),
        });
    }
    for (_, identifier, _) in &bulk.missing {
        lines.push(CleanupCardLine::Field {
            label: identifier.clone(),
            value: "can't tell if merged: worktree already gone".into(),
        });
    }
    for identifier in &bulk.plain {
        lines.push(CleanupCardLine::Field {
            label: identifier.clone(),
            value: "no dispatch".into(),
        });
    }
}

/// The PR line while `m` merges this row.
fn merging_line(row: &CleanupRow) -> String {
    let number = row
        .pr_number()
        .map_or(String::new(), |number| format!(" #{number}"));
    format!("Merging PR{number} with gh…")
}

/// The cleanup card's semantic body: where each task stands, then one line per option saying
/// what it does to the PR or branch and then locally, then (one task) its paths, then the way
/// out. Nothing on it says what happened: that is the run's card.
pub(crate) fn cleanup_overlay<'a>(prompt: &CleanupPrompt, home: Option<&str>) -> QueueOverlay<'a> {
    let merging_ids = prompt
        .merging
        .as_ref()
        .map(|(_, ids)| ids.clone())
        .unwrap_or_default();
    let mut lines = Vec::new();
    let title = match (&prompt.bulk, prompt.rows.first()) {
        (None, Some(row)) => {
            if let Some(settled) = &prompt.settled {
                let reason = settled.first().map_or("", |(_, reason)| reason.as_str());
                lines.push(CleanupCardLine::Text(format!(
                    "{} · nothing changed",
                    capitalized(reason)
                )));
            } else if merging_ids.contains(&row.task_id) {
                lines.push(CleanupCardLine::Text(merging_line(row)));
            } else {
                lines.push(CleanupCardLine::Text(capitalized(&row.verdict_line())));
            }
            format!("Done T{}", row.number)
        }
        (Some(bulk), _) => {
            if let Some(settled) = &prompt.settled {
                for (identifier, reason) in settled {
                    lines.push(CleanupCardLine::Field {
                        label: identifier.clone(),
                        value: unchanged_line(reason),
                    });
                }
            } else {
                for row in &prompt.rows {
                    lines.push(CleanupCardLine::Field {
                        label: format!("T{}", row.number),
                        value: if merging_ids.contains(&row.task_id) {
                            merging_line(row)
                        } else {
                            row.row_line()
                        },
                    });
                }
                bulk_extra_lines(bulk, &mut lines);
            }
            format!("Done {} tasks", bulk_total(prompt, bulk))
        }
        (None, None) => String::new(),
    };
    if let Some(note) = &prompt.merge_note {
        lines.push(CleanupCardLine::Text(format!("can't merge: {note}")));
    }
    let options = prompt.options();
    if !options.is_empty() {
        lines.push(CleanupCardLine::Blank);
        lines.extend(prompt.selector.lines(&options));
    }
    if let (None, Some(row), None) = (&prompt.bulk, prompt.rows.first(), &prompt.settled) {
        lines.push(CleanupCardLine::Blank);
        lines.push(CleanupCardLine::Field {
            label: "worktree".into(),
            value: tilde_path(&row.worktree, home),
        });
        lines.push(CleanupCardLine::Field {
            label: "branch".into(),
            value: row.branch.clone(),
        });
    }
    // `m` is merging: Esc waits for gh, so the card offers no way out until it answers.
    if !prompt.merging() {
        lines.push(CleanupCardLine::Blank);
        lines.push(CleanupCardLine::Esc(
            if prompt.settled.is_some() {
                "esc close"
            } else {
                "esc cancel"
            }
            .into(),
        ));
    }
    QueueOverlay::CleanupConfirm {
        title: plain_title(title),
        lines,
        scroll: prompt.scroll,
        follow: prompt.follow,
    }
}

/// A confirmed card: what happened to each task so far, as it lands.
pub(crate) fn cleanup_run_overlay<'a>(
    prompt: &CleanupPrompt,
    run: &CleanupRun,
) -> QueueOverlay<'a> {
    let finished = run.finished();
    let (landed, total) = run.progress();
    let mut lines = Vec::new();
    let title = match (run.bulk, run.rows.first()) {
        (None, Some(row)) => {
            lines.push(CleanupCardLine::Text(match &row.state {
                CleanupRowState::Kept { full, .. } => format!("Cleanup refused: {full}"),
                _ => match run.row_outcome(row) {
                    Some(outcome) => format!("Done T{} · {outcome}", row.number),
                    None => "Cleaning up…".into(),
                },
            }));
            format!("Done T{}", row.number)
        }
        (bulk, _) => {
            let current = (landed + 1).min(total.max(1));
            for row in &run.rows {
                let value = match &row.state {
                    CleanupRowState::Checking | CleanupRowState::Queued => "waiting".to_string(),
                    CleanupRowState::Removing => format!("Cleaning {current} of {total}…"),
                    _ => run.row_outcome(row).unwrap_or_default(),
                };
                lines.push(CleanupCardLine::Field {
                    label: format!("T{}", row.number),
                    value,
                });
            }
            for (identifier, reason) in &run.refused {
                lines.push(CleanupCardLine::Field {
                    label: identifier.clone(),
                    value: format!("done · can't inspect: {reason}"),
                });
            }
            if let Some(bulk) = &prompt.bulk {
                for (_, identifier, record) in &bulk.missing {
                    let workspace = run
                        .workspaces
                        .iter()
                        .find(|(closed, _)| closed == identifier)
                        .map(|(_, closed)| closed_parts(Some(record), closed))
                        .unwrap_or_default()
                        .iter()
                        .map(|part| format!(" · {part}"))
                        .collect::<String>();
                    lines.push(CleanupCardLine::Field {
                        label: identifier.clone(),
                        value: format!("done · worktree already gone{workspace}"),
                    });
                }
                for identifier in &bulk.plain {
                    lines.push(CleanupCardLine::Field {
                        label: identifier.clone(),
                        value: "done".into(),
                    });
                }
            }
            for (identifier, reason) in &run.unmerged {
                lines.push(CleanupCardLine::Field {
                    label: identifier.clone(),
                    value: unchanged_line(reason),
                });
            }
            let done = bulk.map_or(run.rows.len(), |(done, _)| done);
            format!("Done {} tasks", done + run.unmerged.len())
        }
    };
    lines.push(CleanupCardLine::Blank);
    lines.push(CleanupCardLine::Esc(
        if finished {
            "esc close"
        } else {
            "esc hide, keep cleaning"
        }
        .into(),
    ));
    QueueOverlay::CleanupConfirm {
        title: plain_title(title),
        lines,
        scroll: prompt.scroll,
        follow: false,
    }
}

/// The block card over the cursor task or a marked set.
pub(super) fn block_card_overlay<'a>(
    model: &BoardModel,
    card: &crate::ui::board::BlockCard,
) -> QueueOverlay<'a> {
    use crate::ui::board::{BlockCardField, OnKind};
    let identifier = |id: &uuid::Uuid| {
        model
            .snapshot
            .task(*id)
            .and_then(|task| task.board_identifier())
    };
    let review = card.kind() == crate::domain::BlockKind::Review;
    let noun = if review { "review" } else { "block" };
    let title = match (card.is_edit(), card.targets()) {
        (true, [id]) => format!("edit {noun} {}", identifier(id).unwrap_or_default()),
        (false, [id]) => format!("{noun} {}", identifier(id).unwrap_or_default()),
        (_, targets) => format!("{noun} {} tasks", targets.len()),
    };
    let (focus, cursor) = match card.field() {
        BlockCardField::Why => (0, card.why().cursor()),
        BlockCardField::On if review => (3, card.on_text().cursor()),
        BlockCardField::On => (1, card.on_text().cursor()),
        BlockCardField::Needs => (2, card.needs().cursor()),
        BlockCardField::Done => (0, card.done().cursor()),
        BlockCardField::Check => (1, card.checks().cursor()),
        BlockCardField::Next => (2, card.next().cursor()),
    };
    QueueOverlay::BlockCard(render::BlockCardPaint {
        title: title.trim().to_string(),
        review,
        why: terminal_text(card.why().value()),
        needs: terminal_text(card.needs().value()),
        done: terminal_text(card.done().value()),
        checks: card
            .checks()
            .value()
            .split('\n')
            .map(terminal_text)
            .collect::<Vec<_>>()
            .join("\n"),
        next: terminal_text(card.next().value()),
        on_kind: match card.on_kind() {
            OnKind::You => "you",
            OnKind::Task => "task",
            OnKind::Agent => "agent",
            OnKind::Other => "other",
        },
        on_text: terminal_text(card.on_text().value()),
        focus,
        cursor,
        refusal: card.refusal().map(str::to_string),
        edit: card.is_edit(),
    })
}

/// The bulk start card: one row per task `y` launches (assignee and base), then the start-only
/// and skipped tasks, then its one option and the way out. `default_branch` names the
/// remote default of a launch's repository.
pub(crate) fn dispatch_overlay<'a>(
    prompt: &DispatchPrompt,
    default_branch: impl Fn(&EligibleDispatch) -> String,
    runs_on: impl Fn(&TargetEnv) -> Option<String>,
) -> QueueOverlay<'a> {
    if let Some(relaunch) = &prompt.relaunch {
        return relaunch_overlay(prompt, relaunch, runs_on(&relaunch.env));
    }
    if let Some(start) = &prompt.start_anyway {
        return start_anyway_overlay(prompt, start);
    }
    let count = prompt.launch.len();
    let noun = if count == 1 { "task" } else { "tasks" };
    let title = if count == 0 {
        let starts = prompt.start_only.len();
        let noun = if starts == 1 { "task" } else { "tasks" };
        CleanupTitle {
            full: format!("Start {starts} {noun}?"),
            short: format!("Start {starts}?"),
            bare: "Start".into(),
            question: format!("Start {starts} {noun}?"),
        }
    } else {
        CleanupTitle {
            full: format!("Dispatch {count} {noun}?"),
            short: format!("Dispatch {count}?"),
            bare: "Dispatch".into(),
            question: format!("Dispatch {count} {noun}?"),
        }
    };
    let mut lines = Vec::new();
    for eligible in &prompt.launch {
        let base = match eligible.base() {
            Some(base) => format!("from {base}"),
            None => match default_branch(eligible) {
                default if default == "default" => "from default".to_string(),
                default => format!("from default ({default})"),
            },
        };
        let checking = if prompt.checking() {
            "  checking…"
        } else {
            ""
        };
        let on = runs_on(&eligible.env().cloned().into()).map_or_else(String::new, |env| {
            format!("{}{env}  ", crate::ui::board::RUNS_ON)
        });
        lines.push(CleanupCardLine::Field {
            label: format!("T{}", eligible.number),
            value: format!("@{}  {on}{base}{checking}", eligible.assignee),
        });
    }
    if !prompt.start_only.is_empty() {
        if !lines.is_empty() {
            lines.push(CleanupCardLine::Blank);
        }
        lines.push(CleanupCardLine::Text("start only".into()));
        for (identifier, id) in &prompt.start_only {
            let value =
                if let Some((_, reason)) = prompt.no_launch.iter().find(|(row, _)| row == id) {
                    format!("started · no launch: {reason}")
                } else if prompt.corrections.contains(id) {
                    "status correction, no launch".to_string()
                } else {
                    "started, no launch".to_string()
                };
            lines.push(CleanupCardLine::Field {
                label: identifier.clone(),
                value,
            });
        }
    }
    if !prompt.skipped.is_empty() {
        if !lines.is_empty() {
            lines.push(CleanupCardLine::Blank);
        }
        lines.push(CleanupCardLine::Text("not started".into()));
        for (identifier, reason) in &prompt.skipped {
            lines.push(CleanupCardLine::Field {
                label: identifier.clone(),
                value: reason.clone(),
            });
        }
    }
    start_card(prompt, title, lines, Vec::new())
}

/// A start card's body, then its options, then `trailer` (fields such as the worktree), then
/// the dim `esc cancel` line, one blank line between sections.
fn start_card<'a>(
    prompt: &DispatchPrompt,
    title: CleanupTitle,
    mut lines: Vec<CleanupCardLine>,
    trailer: Vec<CleanupCardLine>,
) -> QueueOverlay<'a> {
    let options = prompt.options();
    if !options.is_empty() {
        if !lines.is_empty() {
            lines.push(CleanupCardLine::Blank);
        }
        lines.extend(prompt.selector.lines(&options));
    }
    if !trailer.is_empty() {
        lines.push(CleanupCardLine::Blank);
        lines.extend(trailer);
    }
    lines.push(CleanupCardLine::Blank);
    lines.push(CleanupCardLine::Esc("esc cancel".into()));
    QueueOverlay::CleanupConfirm {
        title,
        lines,
        scroll: prompt.scroll,
        follow: prompt.follow,
    }
}

/// The launch card: the board opened in an archived project's directory. No title: the one
/// body line asks the question, then the two options and the way out (`esc` keeps it archived).
pub(super) fn launch_overlay<'a>(prompt: &LaunchPrompt) -> QueueOverlay<'a> {
    let name = prompt.name();
    let mut lines = vec![
        CleanupCardLine::Text(format!(
            "project {name} is archived, would you like to unarchive it?"
        )),
        CleanupCardLine::Blank,
    ];
    lines.extend(prompt.selector.lines(&prompt.options()));
    lines.push(CleanupCardLine::Blank);
    lines.push(CleanupCardLine::Esc("esc keep archived".into()));
    QueueOverlay::CleanupConfirm {
        title: CleanupTitle {
            full: String::new(),
            short: String::new(),
            bare: String::new(),
            question: String::new(),
        },
        lines,
        scroll: prompt.scroll,
        follow: prompt.follow,
    }
}

/// The sync card: what was made here and what Home has, for each part that both changed, then the
/// options. All of the text is there, however long: the card scrolls.
pub(super) fn sync_overlay<'a>(prompt: &SyncPrompt) -> QueueOverlay<'a> {
    let trouble = &prompt.trouble;
    let question = match trouble.is_conflict {
        true => "Changed on both sides",
        false => "Not taken",
    };
    let mut lines = vec![
        CleanupCardLine::Text(crate::ui::terminal_text(&trouble.why)),
        CleanupCardLine::Blank,
    ];
    // Each line of a text on its own, and only the first says whose it is.
    let mut field = |label: &str, text: &str| {
        for (at, line) in text.split('\n').enumerate() {
            lines.push(CleanupCardLine::Field {
                label: if at == 0 { label.into() } else { String::new() },
                value: crate::ui::terminal_text(line),
            });
        }
    };
    for task in &trouble.tasks {
        field(&task.name, &task.title);
        for part in &task.parts {
            match &part.home {
                None => field(&part.field, &part.mine),
                Some(home) => {
                    field(&format!("{} mine", part.field), &part.mine);
                    field(&format!("{} {}", part.field, trouble.home), home);
                }
            }
        }
    }
    if trouble.gone {
        lines.push(CleanupCardLine::Blank);
        lines.push(CleanupCardLine::Text(
            "The task is not brought back. Copy what you need from here first.".into(),
        ));
    } else if !trouble.can_keep_mine {
        lines.push(CleanupCardLine::Blank);
        lines.push(CleanupCardLine::Text(crate::ui::terminal_text(&format!(
            "It cannot be made on what {} has now. Copy what you need from here first.",
            trouble.home
        ))));
    }
    if trouble.behind > 0 {
        lines.push(CleanupCardLine::Blank);
        lines.push(CleanupCardLine::Text(match trouble.behind {
            1 => "1 more change waits behind it.".into(),
            more => format!("{more} more changes wait behind it."),
        }));
    }
    lines.push(CleanupCardLine::Blank);
    lines.extend(prompt.selector.lines(&prompt.options()));
    lines.push(CleanupCardLine::Blank);
    lines.push(CleanupCardLine::Esc("esc decide later".into()));
    QueueOverlay::CleanupConfirm {
        title: CleanupTitle {
            full: format!("Change #{} · {question}", trouble.seq),
            short: question.into(),
            bare: format!("#{}", trouble.seq),
            question: question.into(),
        },
        lines,
        scroll: prompt.scroll,
        follow: prompt.follow,
    }
}

/// The card of what was typed on a board that closed. It scrolls, so all of the text is there.
pub(super) fn typed_overlay<'a>(card: &TypedCard) -> QueueOverlay<'a> {
    let mut lines = vec![
        CleanupCardLine::Text("The board closed before this was saved.".into()),
        CleanupCardLine::Blank,
    ];
    for (field, text) in card.text.parts() {
        for (at, line) in text.split('\n').enumerate() {
            lines.push(CleanupCardLine::Field {
                label: if at == 0 { field.into() } else { String::new() },
                value: crate::ui::terminal_text(line),
            });
        }
    }
    lines.push(CleanupCardLine::Blank);
    lines.push(CleanupCardLine::Text("c copies all of it".into()));
    lines.push(CleanupCardLine::Esc("esc discard the text".into()));
    QueueOverlay::CleanupConfirm {
        title: CleanupTitle {
            full: "Not saved".into(),
            short: "Not saved".into(),
            bare: "Not saved".into(),
            question: String::new(),
        },
        lines,
        scroll: card.scroll,
        follow: false,
    }
}

/// The start-anyway card: `T203 runs after T202 (started).` per waiting target.
pub(super) fn start_anyway_overlay<'a>(
    prompt: &DispatchPrompt,
    start: &StartAnywayPrompt,
) -> QueueOverlay<'a> {
    let title = CleanupTitle {
        full: "Start anyway?".into(),
        short: "Start anyway?".into(),
        bare: "Start".into(),
        question: "Start anyway?".into(),
    };
    let lines = start
        .waiting
        .iter()
        .map(|line| CleanupCardLine::Text(format!("{line}.")))
        .collect();
    start_card(prompt, title, lines, Vec::new())
}

/// The relaunch card: one cursor task whose dispatched agent is gone.
pub(super) fn relaunch_overlay<'a>(
    prompt: &DispatchPrompt,
    relaunch: &RelaunchPrompt,
    runs_on: Option<String>,
) -> QueueOverlay<'a> {
    let number = relaunch.number;
    let assignee = &relaunch.assignee;
    let title = CleanupTitle {
        full: format!("T{number} · relaunch @{assignee}?"),
        short: format!("Relaunch @{assignee}?"),
        bare: format!("T{number}"),
        question: format!("Relaunch @{assignee}?"),
    };
    let lines = vec![CleanupCardLine::Text(format!(
        "@{assignee} is no longer running."
    ))];
    let field = |label: &str, value: String| CleanupCardLine::Field {
        label: label.into(),
        value,
    };
    let mut fields = vec![field("worktree", relaunch.worktree.clone())];
    fields.extend(runs_on.map(|env| field(crate::ui::board::RUNS_ON.trim_end(), env)));
    start_card(prompt, title, lines, fields)
}

/// The reply box open under a blocked board row, with the block's why and needs above it; on a
/// review row, the feedback box with done and next above it.
pub(super) fn row_reply_paint(model: &BoardModel) -> Option<render::RowReplyPaint<'_>> {
    let row = model.ui.row_reply()?;
    let block = model
        .snapshot
        .task(row.task)
        .and_then(|task| task.block.as_ref());
    let context = match block {
        Some(block) if block.is_review() => [
            block.done.as_deref().map(|done| ("done   ", done)),
            block.next.as_deref().map(|next| ("next   ", next)),
        ],
        _ => [
            block
                .and_then(|block| block.why.as_deref())
                .map(|why| ("why    ", why)),
            block
                .and_then(|block| block.needs.as_deref())
                .map(|needs| ("needs  ", needs)),
        ],
    };
    Some(render::RowReplyPaint {
        task: row.task,
        context,
        placeholder: &row.editor.placeholder,
        draft: &row.editor.buffer,
        width: &row.editor.width,
        refusal: row.editor.refusal.as_deref(),
        caret: model.input_mode() == BoardInputMode::EditReply,
    })
}
