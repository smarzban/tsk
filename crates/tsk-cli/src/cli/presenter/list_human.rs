//! Human-readable, summary, and TSV output formatters for `tsk list`.

use std::collections::BTreeMap;

use super::error::list_usage;
use super::human::status_name;
use super::list_json::list_agent_json;
use crate::cli::list::{AfterLink, ListFormat, ListOutput, ListResult, ListRow, ListView};
use crate::cli::steps::StepLine;
use crate::cli::CliOutput;
use crate::domain::{HumanStatus, TaskName};
use crate::queue::{GroupBy, SortBy};
use crate::scope::distinct_scope_labels;
use crate::text::terminal_text;

pub fn list(
    results: Vec<ListResult>,
    output: &ListOutput,
    terminal_width: Option<usize>,
) -> CliOutput {
    let json = output.format == ListFormat::Json;
    // `work:` before a number names the task on any machine that calls that Home so.
    let home = output.home.as_ref();
    let home = home.map_or_else(String::new, |home| format!("{home}:"));
    let stdout = if output.count {
        let count: usize = results.iter().map(|result| result.rows.len()).sum();
        if json {
            format!("{}\n", serde_json::json!({ "count": count }))
        } else {
            format!("{count}\n")
        }
    } else if output.summary {
        list_summary(&results, json)
    } else {
        match output.format {
            ListFormat::Json => match list_agent_json(&results, output) {
                Ok(stdout) => stdout,
                Err(reason) => return list_usage(&reason, terminal_width),
            },
            ListFormat::Tsv => list_tsv(&results, &home),
            ListFormat::Human => results
                .iter()
                .map(|result| list_human(result, &home, terminal_width))
                .collect::<Vec<_>>()
                .join("\n"),
        }
    };
    CliOutput {
        stdout,
        stderr: String::new(),
        code: 0,
    }
}

/// `--summary`: how many tasks match, how many need you, and how many sit in each status.
fn list_summary(results: &[ListResult], json: bool) -> String {
    let rows = results.iter().flat_map(|result| &result.rows);
    let order = [
        HumanStatus::Open,
        HumanStatus::Ready,
        HumanStatus::Started,
        HumanStatus::Blocked,
        HumanStatus::Review,
        HumanStatus::Done,
    ];
    let mut counts = [0usize; 6];
    let (mut total, mut needs_you) = (0, 0);
    for row in rows {
        total += 1;
        needs_you += usize::from(row.needs_you);
        if let Some(slot) = order.iter().position(|status| *status == row.status) {
            counts[slot] += 1;
        }
    }
    // Done is listed only when a listing includes done tasks.
    let shown = |slot: usize| slot < 5 || counts[5] > 0;
    if json {
        let by_status: serde_json::Map<String, serde_json::Value> = order
            .iter()
            .enumerate()
            .filter(|(slot, _)| shown(*slot))
            .map(|(slot, status)| (status_name(*status).to_string(), counts[slot].into()))
            .collect();
        return format!(
            "{}\n",
            serde_json::json!({ "total": total, "needs_you": needs_you, "by_status": by_status })
        );
    }
    let mut line = format!("{total} tasks · {needs_you} need you");
    for (slot, status) in order.iter().enumerate().filter(|(slot, _)| shown(*slot)) {
        line.push_str(&format!(" · {} {}", counts[slot], status_name(*status)));
    }
    line.push('\n');
    line
}

/// `--format tsv`: `T<n>`, status, project or `desk`, thread, assignee and title per line,
/// `-` for an empty field. Control characters become spaces, so no field forges a row.
fn list_tsv(results: &[ListResult], home: &str) -> String {
    let rows: Vec<&ListRow> = results.iter().flat_map(|result| &result.rows).collect();
    let labels = distinct_scope_labels(rows.iter().map(|row| row.project.clone()), |path| {
        rows.iter()
            .find(|row| row.project.as_deref() == Some(path))
            .and_then(|row| row.project_title.clone())
    });
    let field = |text: &str| -> String {
        let clean: String = text
            .chars()
            .map(|c| if c.is_control() { ' ' } else { c })
            .collect();
        if clean.is_empty() {
            "-".into()
        } else {
            clean
        }
    };
    let mut out = String::new();
    for row in rows {
        let scope = labels
            .get(&row.project)
            .map(String::as_str)
            .unwrap_or("desk");
        out.push_str(&format!(
            "{home}{}\t{}\t{}\t{}\t{}\t{}\n",
            row.number,
            status_name(row.status),
            field(scope),
            field(row.thread.as_deref().unwrap_or("")),
            field(row.assignee.as_deref().unwrap_or("")),
            field(&row.title),
        ));
    }
    out
}

fn list_human(result: &ListResult, home: &str, terminal_width: Option<usize>) -> String {
    let output_width = terminal_width.unwrap_or(usize::MAX);
    let groups: &[(Option<HumanStatus>, &str)] = match result.view {
        ListView::Open => &[
            (Some(HumanStatus::Started), "STARTED"),
            (Some(HumanStatus::Ready), "READY"),
            (Some(HumanStatus::Open), "OPEN"),
            (Some(HumanStatus::Blocked), "BLOCKED"),
            (Some(HumanStatus::Review), "REVIEW"),
            // Only `--status` with `done` brings done tasks into the live listing.
            (Some(HumanStatus::Done), "DONE"),
        ],
        ListView::Done => &[(None, "DONE")],
        ListView::Deleted => &[(None, "DELETED")],
        ListView::Archived => &[(None, "ARCHIVED")],
    };
    let mut output = String::new();
    let labels = result.include_scope.then(|| scope_labels(&result.rows));
    for (status, heading) in groups {
        let rows = result
            .rows
            .iter()
            .filter(|row| status.is_none_or(|status| row.status == status))
            .collect::<Vec<_>>();
        if rows.is_empty() {
            continue;
        }
        if !output.is_empty() {
            output.push('\n');
        }
        append_wrapped(&mut output, "", "", heading, output_width);
        if result.group != GroupBy::None {
            append_arranged_groups(
                &mut output,
                home,
                rows,
                result.group,
                labels.as_ref(),
                output_width,
            );
        } else if result.include_scope && result.sort != SortBy::Recent {
            // Sorted like the board's ungrouped section: one run per status, each row
            // naming its scope, so scope groups cannot undo the order.
            let labels = labels.as_ref().expect("scope labels");
            for row in rows {
                let scope =
                    terminal_text(labels.get(&row.project).expect("label for displayed scope"));
                append_row(
                    &mut output,
                    row,
                    (" ", home),
                    output_width,
                    true,
                    true,
                    Some(&scope),
                );
            }
        } else if result.include_scope {
            append_scope_groups(
                &mut output,
                home,
                rows,
                labels.as_ref().expect("scope labels"),
                output_width,
            );
        } else {
            append_rows(
                &mut output,
                home,
                &rows,
                " ",
                output_width,
                result.direct.is_none(),
            );
            if let Some(direct) = result.direct.as_ref() {
                append_direct_details(
                    &mut output,
                    direct.notes.as_deref(),
                    &direct.steps,
                    &direct.artifacts,
                    rows[0],
                    " ",
                    output_width,
                );
                append_activity(&mut output, &direct.trail, " ", output_width);
            }
        }
    }
    output
}

/// `--group` sub-headings under one status: consecutive rows sharing a group label.
/// Rows drop the grouped dimension; across scopes a thread or assignee group names each
/// row's scope.
fn append_arranged_groups(
    output: &mut String,
    home: &str,
    rows: Vec<&ListRow>,
    group: GroupBy,
    labels: Option<&BTreeMap<Option<String>, String>>,
    output_width: usize,
) {
    let mut start = 0;
    while start < rows.len() {
        let label = rows[start].group.as_deref().unwrap_or_default();
        let end = rows[start..]
            .iter()
            .position(|row| row.group.as_deref().unwrap_or_default() != label)
            .map_or(rows.len(), |offset| start + offset);
        append_wrapped(output, "  ", "  ", &terminal_text(label), output_width);
        let scope_labels = labels.filter(|_| group != GroupBy::Project);
        for row in &rows[start..end] {
            let suffix = scope_labels.map(|labels| {
                terminal_text(labels.get(&row.project).expect("label for displayed scope"))
            });
            append_row(
                output,
                row,
                ("    ", home),
                output_width,
                group != GroupBy::Thread,
                group != GroupBy::Assignee,
                suffix.as_deref(),
            );
        }
        start = end;
    }
}

fn append_scope_groups(
    output: &mut String,
    home: &str,
    rows: Vec<&ListRow>,
    labels: &BTreeMap<Option<String>, String>,
    output_width: usize,
) {
    let mut scopes = Vec::<(Option<&str>, Vec<&ListRow>)>::new();
    for row in rows {
        let scope = row.project.as_deref();
        match scopes
            .iter_mut()
            .find(|(group_scope, _)| *group_scope == scope)
        {
            Some((_, rows)) => rows.push(row),
            None => scopes.push((scope, vec![row])),
        }
    }
    for (scope, rows) in scopes {
        let label = terminal_text(
            labels
                .get(&scope.map(str::to_owned))
                .expect("label for displayed scope"),
        );
        append_wrapped(output, "  ", "  ", &label, output_width);
        append_rows(output, home, &rows, "    ", output_width, true);
    }
}

fn append_rows(
    output: &mut String,
    home: &str,
    rows: &[&ListRow],
    indent: &str,
    output_width: usize,
    include_thread: bool,
) {
    for row in rows {
        append_row(
            output,
            row,
            (indent, home),
            output_width,
            include_thread,
            include_thread,
            None,
        );
    }
}

/// `T2`, `T2 (done)`, or `L-a3f2 (pending)` for one that Home has not numbered yet.
fn after_text(link: &AfterLink) -> String {
    match (link.done, link.pending) {
        (true, _) => format!("{} (done)", link.name),
        (_, true) => format!("{} (pending)", link.name),
        _ => link.name.to_string(),
    }
}

/// One task row. `include_assignee` paints `@assignee` and `⎇ base`; `due` shows when either
/// flag does. Both flags drop out for a direct listing (detail blocks carry them) and each
/// drops out for the dimension a group names. `home` stands before the number, or is empty.
fn append_row(
    output: &mut String,
    row: &ListRow,
    (indent, home): (&str, &str),
    output_width: usize,
    include_thread: bool,
    include_assignee: bool,
    scope: Option<&str>,
) {
    let mut content = terminal_text(&row.title);
    if include_assignee {
        if let Some(assignee) = row.assignee.as_deref() {
            content.push(' ');
            content.push_str(&crate::queue::assignee_handle(assignee));
        }
        if let Some(base) = row.base.as_deref() {
            content.push_str(" ⎇ ");
            content.push_str(&terminal_text(base));
        }
        if let Some(env) = row.env.as_deref() {
            content.push_str(" env ");
            content.push_str(&terminal_text(env));
            content.push_str(approval_note(row));
        }
        if let Some(checkout) = row.checkout {
            content.push_str(" checkout ");
            content.push_str(checkout.name());
        }
    }
    if include_thread || include_assignee {
        if let Some(due) = row.due.as_deref() {
            content.push_str(" due ");
            content.push_str(&terminal_text(due));
        }
    }
    if include_thread {
        if let Some(thread) = row.thread.as_deref() {
            content.push_str(" #");
            content.push_str(&terminal_text(thread));
        }
    }
    if row.archived.is_none() {
        if let Some(progress) =
            crate::queue::step_progress_label(row.status, row.steps_done, row.steps_total)
        {
            content.push_str(" · ");
            content.push_str(&progress);
        }
    }
    // Nobody can look up a task that Home has not numbered yet, so the row itself says that it is
    // waited for.
    let unnumbered = row.after.iter().filter(|link| !link.done);
    let unnumbered = unnumbered.filter(|link| link.name.number().is_none());
    let unnumbered: Vec<String> = unnumbered.map(after_text).collect();
    if (include_thread || include_assignee) && !unnumbered.is_empty() {
        content.push_str(" · after ");
        content.push_str(&unnumbered.join(", "));
    }
    if let Some(scope) = scope {
        content.push_str(" · ");
        content.push_str(scope);
    }
    if let Some(mark) = row.archived {
        content.push_str(" · ");
        content.push_str(mark);
    }
    let first_prefix = match row.number {
        TaskName::Number(number) if home.is_empty() => format!("{indent}- {number} "),
        name => format!("{indent}- {home}{name} "),
    };
    let continuation_prefix = " ".repeat(first_prefix.len());
    append_wrapped(
        output,
        &first_prefix,
        &continuation_prefix,
        &content,
        output_width,
    );
    if let Some(why) = row.blocked_why.as_deref() {
        append_wrapped(
            output,
            &continuation_prefix,
            &continuation_prefix,
            &terminal_text(&format!("blocked: {why}")),
            output_width,
        );
    }
}

/// Direct detail is an ordered set of present blocks. Blank rows separate only
/// adjacent blocks that exist: notes, steps, artifacts, assignee, base, then thread.
fn append_direct_details(
    output: &mut String,
    notes: Option<&str>,
    steps: &[StepLine],
    artifacts: &[crate::domain::Artifact],
    row: &ListRow,
    indent: &str,
    output_width: usize,
) {
    let assignee = row.assignee.as_deref();
    let base = row.base.as_deref();
    let thread = row.thread.as_deref();
    let mut has_prior = false;
    let detail_prefix = format!("{indent}  ");
    if let Some(notes) = notes {
        append_wrapped(output, &detail_prefix, &detail_prefix, notes, output_width);
        has_prior = true;
    }
    if !steps.is_empty() {
        if has_prior {
            output.push('\n');
        }
        append_step_lines(output, steps, indent, output_width);
        has_prior = true;
    }
    if !artifacts.is_empty() {
        if has_prior {
            output.push('\n');
        }
        for artifact in artifacts {
            let line = match artifact.distinct_label() {
                Some(label) => format!("◆ {label} · {}", artifact.target),
                None => format!("◆ {}", artifact.target),
            };
            append_wrapped(
                output,
                &detail_prefix,
                &detail_prefix,
                &terminal_text(&line),
                output_width,
            );
        }
        has_prior = true;
    }
    if let Some(assignee) = assignee {
        if has_prior {
            output.push('\n');
        }
        let assignee = crate::queue::assignee_handle(assignee);
        append_wrapped(
            output,
            &detail_prefix,
            &detail_prefix,
            &assignee,
            output_width,
        );
        has_prior = true;
    }
    if let Some(base) = base {
        if has_prior {
            output.push('\n');
        }
        let base = terminal_text(&format!("⎇ {base}"));
        append_wrapped(output, &detail_prefix, &detail_prefix, &base, output_width);
        has_prior = true;
    }
    if let Some(env) = row.env.as_deref() {
        if has_prior {
            output.push('\n');
        }
        let env = format!("env {}{}", terminal_text(env), approval_note(row));
        append_wrapped(output, &detail_prefix, &detail_prefix, &env, output_width);
        has_prior = true;
    }
    if let Some(checkout) = row.checkout {
        if has_prior {
            output.push('\n');
        }
        let checkout = format!("checkout {}", checkout.name());
        append_wrapped(
            output,
            &detail_prefix,
            &detail_prefix,
            &checkout,
            output_width,
        );
        has_prior = true;
    }
    if let Some(due) = row.due.as_deref() {
        if has_prior {
            output.push('\n');
        }
        let due = format!("due {}", terminal_text(due));
        append_wrapped(output, &detail_prefix, &detail_prefix, &due, output_width);
        has_prior = true;
    }
    for (word, numbers) in [
        (
            "after",
            row.after.iter().map(after_text).collect::<Vec<_>>(),
        ),
        (
            "before",
            row.before
                .iter()
                .map(|number| format!("T{number}"))
                .collect(),
        ),
    ] {
        if numbers.is_empty() {
            continue;
        }
        if has_prior {
            output.push('\n');
        }
        let line = format!("{word} {}", numbers.join(", "));
        append_wrapped(output, &detail_prefix, &detail_prefix, &line, output_width);
        has_prior = true;
    }
    if let Some(thread) = thread {
        if has_prior {
            output.push('\n');
        }
        let thread = terminal_text(&format!("#{thread}"));
        append_wrapped(
            output,
            &detail_prefix,
            &detail_prefix,
            &thread,
            output_width,
        );
    }
}

/// The latest paper-trail entries under an `activity` heading, newest first.
fn append_activity(
    output: &mut String,
    trail: &[crate::activity::TrailEntry],
    indent: &str,
    output_width: usize,
) {
    if trail.is_empty() {
        return;
    }
    let now = std::time::SystemTime::now();
    let prefix = format!("{indent}  ");
    output.push('\n');
    append_wrapped(output, &prefix, &prefix, "activity", output_width);
    for entry in trail.iter().take(crate::activity::LATEST) {
        append_wrapped(
            output,
            &format!("{prefix}  "),
            &format!("{prefix}  "),
            &terminal_text(&entry.line(now)),
            output_width,
        );
    }
    if trail.len() > crate::activity::LATEST {
        append_wrapped(
            output,
            &format!("{prefix}  "),
            &format!("{prefix}  "),
            &format!("+ {} earlier", trail.len() - crate::activity::LATEST),
            output_width,
        );
    }
}

/// One line per step: state and text, with continuation rows aligned under text.
fn append_step_lines(output: &mut String, steps: &[StepLine], indent: &str, output_width: usize) {
    for step in steps {
        let first_prefix = format!("{indent}  [{}] ", if step.done { 'x' } else { ' ' });
        let continuation_prefix = " ".repeat(first_prefix.len());
        append_wrapped(
            output,
            &first_prefix,
            &continuation_prefix,
            &terminal_text(&step.text),
            output_width,
        );
    }
}

/// Wrap list help and errors while preserving each logical line's leading
/// indentation. Redirected output is returned byte-for-byte.
pub(super) fn wrap_list_document(text: &str, terminal_width: Option<usize>) -> String {
    let Some(output_width) = terminal_width else {
        return text.to_owned();
    };
    let lines = crate::text::split_line_breaks(text).collect::<Vec<_>>();
    let has_trailing_break = text.ends_with('\n') || text.ends_with('\r');
    let mut output = String::new();
    for (index, line) in lines.iter().enumerate() {
        if has_trailing_break && index + 1 == lines.len() && line.is_empty() {
            continue;
        }
        let indent_len = line.bytes().take_while(|byte| *byte == b' ').count();
        let (prefix, content) = line.split_at(indent_len);
        append_wrapped(&mut output, prefix, prefix, content, output_width);
    }
    if !has_trailing_break {
        output.pop();
    }
    output
}

/// Append text within one terminal width. Prefixes are ASCII CLI chrome, so
/// their byte lengths are also their display widths.
pub(super) fn append_wrapped(
    output: &mut String,
    first_prefix: &str,
    continuation_prefix: &str,
    text: &str,
    output_width: usize,
) {
    let content_width = output_width.saturating_sub(first_prefix.len()).max(1);
    for (index, row) in crate::wrap::wrap_text_lines(text, content_width)
        .into_iter()
        .enumerate()
    {
        output.push_str(if index == 0 {
            first_prefix
        } else {
            continuation_prefix
        });
        output.push_str(&row);
        output.push('\n');
    }
}

fn scope_labels(rows: &[ListRow]) -> BTreeMap<Option<String>, String> {
    distinct_scope_labels(rows.iter().map(|row| row.project.clone()), |path| {
        rows.iter()
            .find(|row| row.project.as_deref() == Some(path))
            .and_then(|row| row.project_title.clone())
    })
}
/// What stands between a task and its launch on another machine.
fn approval_note(row: &ListRow) -> &'static str {
    match row.approval {
        Some("needed") => " · needs your approval",
        Some(_) => " · approved",
        None => "",
    }
}
