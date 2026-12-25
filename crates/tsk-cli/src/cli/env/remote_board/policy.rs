//! What a board on another machine may change on this one. Everything here is judged against the
//! store, whatever the other side checked: on a linked machine every agent runs as the user who
//! opened the board there, and can send what it likes.
//!
//! Tasks may change. What makes this machine act later may not: a dispatch record names the
//! worktree a cleanup removes, an artifact is opened with a key, a reply of the owner's is given
//! to agents as theirs, and a task that waits on others may launch an agent when they are done.

use std::collections::HashSet;

use uuid::Uuid;

use crate::cli::env::relay::relayed_actor;
use crate::domain::{
    normalize_project_title, normalize_thread, parse_due, Block, BlockKind, ChangeSet, DomainState,
    EnvId, HumanStatus, Reply, Task, TaskScope, UndoEntry, BLOCK_TEXT_MAX, OWNER,
    STORE_FORMAT_VERSION, UNDO_CAP,
};
use crate::git_base::is_valid_branch_ref;
use crate::scope::parse_remote_project_key;

/// Whose board it is that sent the changes.
pub(super) enum Sender<'a> {
    /// The user of this machine, logged in over ssh.
    Owner,
    /// Whoever runs programs on the linked machine `env`.
    Linked {
        env: &'a EnvId,
        name: &'a str,
        /// How the owner's handle reads, which nobody there may take.
        owner: Option<&'a str>,
    },
}

impl Sender<'_> {
    /// Who a change is recorded as made by when the other side says `claimed`.
    pub(super) fn signs(&self, claimed: &str) -> String {
        match self {
            Self::Owner => claimed.to_string(),
            Self::Linked { env, name, owner } => relayed_actor(claimed, env, name, *owner),
        }
    }
}

/// Leave in `changes` what `sender` may change on `board`, signed as theirs, or say why not. A
/// change that is on the board already is taken out: its answer was lost, and it comes again.
pub(super) fn admit(
    board: &DomainState,
    changes: &mut ChangeSet,
    sender: &Sender,
) -> Result<(), String> {
    if changes.format != STORE_FORMAT_VERSION {
        return Err("the two machines run different versions of tsk; update the older one".into());
    }
    let mut finished = HashSet::new();
    for mut task in std::mem::take(&mut changes.tasks) {
        let stored = board.get(task.id);
        let label = label(&task);
        match stored {
            Some(stored) if stored.revision == task.revision => continue,
            Some(stored) if task.merge_base_revision != Some(stored.revision) => {
                return Err(format!("{label} changed on the board meanwhile"));
            }
            None if task.number.is_some() || task.notice.is_some() => {
                return Err(format!("{label} is no longer on the board"));
            }
            _ => {}
        }
        check(board, stored, &task, sender).map_err(|reason| format!("{label}: {reason}"))?;
        check_launch(board, stored, &task, sender)
            .map_err(|reason| format!("{label}: {reason}"))?;
        sign(stored, &mut task, sender).map_err(|reason| format!("{label}: {reason}"))?;
        let was_done = stored.is_some_and(|stored| stored.status == HumanStatus::Done);
        if task.status == HumanStatus::Done && !was_done {
            finished.insert(task.id);
        }
        changes.tasks.push(task);
    }
    changes.completed.retain(|id| finished.contains(id));
    for (key, change) in &changes.projects {
        if !is_project(board, key) {
            return Err(format!("no project {key} on the board"));
        }
        if let Some(title) = &change.title {
            let given = normalize_project_title(title).unwrap_or_default();
            let titled = board.clone().set_project_title(key, title);
            titled.map_err(|error| error.to_string())?;
            if given != *title {
                return Err("that is no project title".into());
            }
        }
    }
    if let Some(name) = changes.hidden.keys().find(|name| !is_name(name)) {
        return Err(format!("{name:?} is no assignee name"));
    }
    if let Sender::Linked { .. } = sender {
        changes.undo.retain(|entry| tells_the_truth(board, entry));
    }
    let excess = changes.undo.len().saturating_sub(UNDO_CAP);
    changes.undo.drain(..excess);
    Ok(())
}

fn label(task: &Task) -> String {
    task.board_identifier()
        .unwrap_or_else(|| "the new task".into())
}

fn is_name(name: &str) -> bool {
    normalize_thread(name).as_deref() == Ok(name)
}

fn is_project(board: &DomainState, key: &str) -> bool {
    let named = |task: &Task| matches!(&task.scope, TaskScope::Project { path } if path == key);
    board.projects().contains_key(key) || board.tasks().iter().any(|task| named(task))
}

/// Whether `task` may take the place of `stored`. Names every field, so a new one has to be
/// decided on here before this compiles.
fn check(
    board: &DomainState,
    stored: Option<&Task>,
    task: &Task,
    sender: &Sender,
) -> Result<(), String> {
    let Task {
        id,
        number,
        notice,
        dispatch,
        env,
        artifacts,
        created_at,
        title,
        thread,
        assignee,
        base,
        due,
        after,
        scope,
        status,
        block,
        past_blocks,
        steps,
        history,
        // Text, flags, and what the merge goes by.
        revision: _,
        merge_base_revision: _,
        notes: _,
        assignee_kind: _,
        provenance: _,
        soft_deleted: _,
        archived: _,
        updated_at: _,
    } = task;
    let only_here = |what: &str| Err(format!("{what} changes only on the board's own machine"));
    let was = |same: fn(&Task, &Task) -> bool| stored.is_some_and(|stored| same(stored, task));

    // The board's own. `None` is what a new task has of each.
    if stored.and_then(|stored| stored.number) != *number
        || stored.and_then(|stored| stored.notice.as_ref()) != notice.as_ref()
    {
        return only_here("a number");
    }
    if stored.and_then(|stored| stored.dispatch.as_ref()) != dispatch.as_ref() {
        return only_here("a dispatch record");
    }
    if stored.is_some_and(|stored| stored.created_at != *created_at) {
        return only_here("when a task was made");
    }
    let undone = |leaf: &dyn Fn(&UndoEntry) -> bool| {
        let entries = board.undo_entries().iter();
        entries.flat_map(UndoEntry::leaf_entries).any(leaf)
    };
    let env_undone = || {
        undone(
            &|leaf| matches!(leaf, UndoEntry::SetEnv { id: of, previous, .. } if of == id && previous == env),
        )
    };
    if stored.and_then(|stored| stored.env.as_ref()) != env.as_ref() && !env_undone() {
        return only_here("the machine a task runs on");
    }
    let artifacts_undone = || {
        undone(
            &|leaf| matches!(leaf, UndoEntry::Artifacts { id: of, previous, .. } if of == id && previous == artifacts),
        )
    };
    let kept = |artifact| stored.is_some_and(|stored| stored.artifacts.contains(artifact));
    if !artifacts.iter().all(kept) && !artifacts_undone() {
        return only_here("an artifact");
    }

    // The rest is as the board itself would have it.
    if title.trim().is_empty() || title.trim() != title {
        return Err("title must be non-empty after trim".into());
    }
    if !was(|stored, task| stored.thread == task.thread)
        && thread.as_deref().is_some_and(|name| !is_name(name))
    {
        return Err("that is no thread name".into());
    }
    if !was(|stored, task| stored.assignee == task.assignee)
        && assignee.as_deref().is_some_and(|name| !is_name(name))
    {
        return Err("that is no assignee name".into());
    }
    if !was(|stored, task| stored.base == task.base)
        && base
            .as_deref()
            .is_some_and(|base| !is_valid_branch_ref(base))
    {
        return Err("that is no branch name".into());
    }
    if !was(|stored, task| stored.due == task.due)
        && due.as_deref().is_some_and(|due| parse_due(due).is_err())
    {
        return Err("that is no due day".into());
    }
    if !was(|stored, task| stored.after == task.after) && !after.is_empty() {
        check_after(board, stored, *id, after)?;
    }
    if !was(|stored, task| stored.scope == task.scope) {
        check_scope(board, scope, sender)?;
    }
    if steps.iter().any(|step| step.text.trim().is_empty()) {
        return Err("step text must be non-empty after trim".into());
    }
    if block
        .as_ref()
        .is_some_and(|block| BlockKind::for_status(*status) != Some(block.kind))
    {
        return Err("its open record does not fit its status".into());
    }
    let records = block.iter().chain(past_blocks);
    if records
        .flat_map(texts)
        .any(|text| text.len() > BLOCK_TEXT_MAX)
    {
        return Err(format!("a text is longer than {BLOCK_TEXT_MAX} bytes"));
    }
    if stored.is_some_and(|stored| !history.starts_with(&stored.history)) {
        return only_here("a paper trail");
    }
    Ok(())
}

fn check_after(
    board: &DomainState,
    stored: Option<&Task>,
    id: Uuid,
    after: &[u64],
) -> Result<(), String> {
    if stored.is_some() {
        let checked = board.check_after(id, after);
        return checked.map_err(|error| error.to_string());
    }
    // Nothing runs after a new task, so it only has to name tasks that are there.
    let unknown = after
        .iter()
        .find(|number| board.task_by_number(**number).is_none());
    unknown.map_or(Ok(()), |number| {
        Err(format!("T{number} is not on the board"))
    })
}

/// A project of the board, or a new one on the sender's own machine. A path the board does not
/// know would be one of this disk, picked from another machine.
fn check_scope(board: &DomainState, scope: &TaskScope, sender: &Sender) -> Result<(), String> {
    let TaskScope::Project { path } = scope else {
        return Ok(());
    };
    let theirs = parse_remote_project_key(path).is_some_and(|(env, _)| match sender {
        Sender::Owner => board.environments().contains_key(&env),
        Sender::Linked { env: own, .. } => env == **own,
    });
    if theirs || is_project(board, path) {
        Ok(())
    } else {
        Err(format!("no project {path} on the board"))
    }
}

fn texts(record: &Block) -> impl Iterator<Item = &String> {
    let said = [&record.why, &record.needs, &record.done, &record.next];
    said.into_iter()
        .flatten()
        .chain(&record.options)
        .chain(record.checks.iter().map(|check| &check.text))
        .chain(record.replies.iter().map(|reply| &reply.text))
}

fn records(task: &Task) -> impl Iterator<Item = &Block> {
    task.block.iter().chain(&task.past_blocks)
}

/// Have everything new in `task` made by who sent it, and nobody else's words changed for the
/// owner's. For the owner nothing needs it.
fn sign(stored: Option<&Task>, task: &mut Task, sender: &Sender) -> Result<(), String> {
    if let Sender::Owner = sender {
        return Ok(());
    }
    let known_events = stored.map_or(0, |stored| stored.history.len());
    for event in &mut task.history[known_events..] {
        event.by = Some(sender.signs(event.by.as_deref().unwrap_or(OWNER)));
    }
    let known_records: Vec<&Block> = stored.into_iter().flat_map(records).collect();
    let mut known_replies: Vec<&Reply> = known_records
        .iter()
        .flat_map(|record| &record.replies)
        .collect();
    for record in task.block.iter_mut().chain(&mut task.past_blocks) {
        let before = known_records.iter().find(|before| {
            (before.kind, before.at, &before.by) == (record.kind, record.at, &record.by)
        });
        if before.is_none() {
            record.by = sender.signs(&record.by);
        }
        let closed_before = before.is_some_and(|before| before.closed_by == record.closed_by);
        if let Some(closer) = record.closed_by.as_mut().filter(|_| !closed_before) {
            *closer = sender.signs(closer);
        }
        for reply in &mut record.replies {
            match known_replies.iter().position(|known| *known == reply) {
                Some(known) => drop(known_replies.swap_remove(known)),
                None => reply.by = sender.signs(&reply.by),
            }
        }
    }
    if known_replies.iter().any(|reply| reply.is_owner()) {
        return Err("the owner's replies change only on the board's own machine".into());
    }
    Ok(())
}

/// Whether undoing `entry` brings back what the board has: whoever presses the key there signs
/// what it puts back. One board save is one change, so nothing honest is lost.
fn tells_the_truth(board: &DomainState, entry: &UndoEntry) -> bool {
    let known = |leaf: &UndoEntry| {
        let mut entries = board.undo_entries().iter();
        entries.any(|entry| entry.leaf_entries().contains(&leaf))
    };
    let was = |id: &Uuid, same: &dyn Fn(&Task) -> bool| board.get(*id).is_some_and(same);
    entry.leaf_entries().into_iter().all(|leaf| match leaf {
        _ if known(leaf) => true,
        // No board makes these.
        UndoEntry::EditRecord { .. } | UndoEntry::Artifacts { .. } => false,
        UndoEntry::SetEnv { id, previous, .. } => was(id, &|task| task.env == *previous),
        UndoEntry::SetBase { id, previous, .. } => was(id, &|task| task.base == *previous),
        UndoEntry::Assign {
            id,
            previous,
            previous_kind,
            ..
        } => was(id, &|task| {
            task.assignee == *previous
                && (previous.is_none() || task.assignee_kind == *previous_kind)
        }),
        UndoEntry::Complete { id, previous, .. }
        | UndoEntry::Block { id, previous, .. }
        | UndoEntry::Start { id, previous, .. }
        | UndoEntry::Status { id, previous, .. } => was(id, &|task| task.status == *previous),
        UndoEntry::Steps { id, previous, .. } => was(id, &|task| task.steps == *previous),
        UndoEntry::Archive { id, previous, .. } => was(id, &|task| task.archived == *previous),
        UndoEntry::SetAfter { id, previous, .. } => was(id, &|task| task.after == *previous),
        UndoEntry::SetOn { id, previous, .. } => was(id, &|task| {
            let record = task.block.as_ref();
            record.is_some_and(|record| record.on == *previous)
        }),
        UndoEntry::ProjectTitle { path, previous, .. } => {
            board.project_title(path) == previous.as_deref()
        }
        // Nothing to put back but what they say themselves.
        UndoEntry::SoftDelete { .. }
        | UndoEntry::HideAssignee { .. }
        | UndoEntry::ShowAssignee { .. }
        | UndoEntry::Batch { .. } => true,
    })
}

/// A ready task of an agent that waits on others launches by itself once they are done, whoever
/// finishes them. On any machine but the sender's own, that agent would be given words that
/// nobody there read, so a linked machine neither makes such a task nor changes what one says.
fn check_launch(
    board: &DomainState,
    stored: Option<&Task>,
    task: &Task,
    sender: &Sender,
) -> Result<(), String> {
    let Sender::Linked { env, .. } = sender else {
        return Ok(());
    };
    let launches = task.status == HumanStatus::Ready
        && !task.after.is_empty()
        && task.agent_assignee().is_some()
        && task.dispatch.is_none()
        && board.env_of(task).as_ref() != Some(*env);
    let same = |stored: &Task| {
        (stored.status, &stored.after, &stored.assignee, &stored.base)
            == (task.status, &task.after, &task.assignee, &task.base)
            && (&stored.title, &stored.notes, &stored.steps, &stored.scope)
                == (&task.title, &task.notes, &task.steps, &task.scope)
            && (stored.assignee_kind, &stored.artifacts) == (task.assignee_kind, &task.artifacts)
    };
    if launches && !stored.is_some_and(same) {
        return Err(
            "a ready task whose agent starts by itself is set up only on the board's own machine"
                .into(),
        );
    }
    Ok(())
}

#[cfg(test)]
mod tests;
