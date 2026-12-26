//! What a board on another machine may change on this one. Everything here is judged against the
//! store, whatever the other side checked: on a linked machine every agent runs as the user who
//! opened the board there, and can send what it likes.
//!
//! Tasks may change. What makes this machine act later may not: a dispatch record names the
//! worktree a cleanup removes, an artifact is opened with a key, a reply of the owner's is given
//! to agents as theirs, and a task that waits on others may launch an agent when they are done.

use std::collections::{HashMap, HashSet};

use uuid::Uuid;

use crate::cli::env::relay::relayed_actor;
use crate::domain::{
    normalize_project_title, normalize_thread, parse_due, Block, BlockKind, ChangeSet, DomainState,
    EnvId, HumanStatus, ProjectChange, Reply, TargetEnv, Task, TaskScope, UndoEntry,
    BLOCK_TEXT_MAX, OWNER, STORE_FORMAT_VERSION, UNDO_CAP,
};
use crate::git_base::is_valid_branch_ref;
use crate::scope::{parse_remote_project_key, paths_equivalent};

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
///
/// `moved_on`: the board was saved since the state the changes were made on. A task tells by its
/// revision whether that was about it. A project or a name has none, so a change of one is then
/// refused unless the board has it: it may have been saved before, and changed again since.
pub(super) fn admit(
    board: &DomainState,
    changes: &mut ChangeSet,
    sender: &Sender,
    moved_on: bool,
) -> Result<(), String> {
    if changes.format != STORE_FORMAT_VERSION {
        return Err("the two machines run different versions of tsk; update the older one".into());
    }
    let mut finished = HashSet::new();
    let mut seen_ids = HashSet::new();
    for mut task in std::mem::take(&mut changes.tasks) {
        let label = label(&task);
        if !seen_ids.insert(task.id) {
            return Err(format!("{label} appears more than once in one save"));
        }
        let stored = board.get(task.id);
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
    leave_out_what_is_there(board, changes);
    if moved_on && !(changes.projects.is_empty() && changes.hidden.is_empty()) {
        return Err("the board changed meanwhile; cancel, look again, and repeat it".into());
    }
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
    if let Sender::Linked { env, .. } = sender {
        let known = board.undo_entries();
        let mut undo = std::mem::take(&mut changes.undo);
        undo.retain(|entry| known.contains(entry) || tells_the_truth(board, entry));
        changes.undo = without_what_arms(board, &changes.tasks, undo, sender);
        for (key, change) in &changes.projects {
            if change.archived == Some(false)
                && board.is_project_archived(key)
                && unarchive_exposes_armed(board, &changes.tasks, &changes.undo, key, env)
            {
                return Err(ARMED_REFUSAL.into());
            }
        }
    }
    let excess = changes.undo.len().saturating_sub(UNDO_CAP);
    changes.undo.drain(..excess);
    Ok(())
}

/// Take out of `changes` what `board` has of projects and hidden names.
fn leave_out_what_is_there(board: &DomainState, changes: &mut ChangeSet) {
    changes.projects.retain(|key, change| {
        let titled = board.project_title(key).unwrap_or_default();
        change.title.take_if(|title| title.as_str() == titled);
        let archived = board.is_project_archived(key);
        change.archived.take_if(|wanted| *wanted == archived);
        *change != ProjectChange::default()
    });
    let hidden = board.hidden_assignees();
    changes
        .hidden
        .retain(|name, wanted| hidden.contains(name) != *wanted);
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
        after_ids,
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
    // Nothing there names one by id yet, and what a task waits on decides when its agent starts.
    if stored.map_or(&[][..], |stored| &stored.after_ids) != after_ids.as_slice() {
        return only_here("a prerequisite named by id");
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
    let has_active_dispatch =
        stored.is_some_and(|stored| stored.dispatch.as_ref().is_some_and(|run| !run.cleaned));
    if stored.and_then(|stored| stored.env.as_ref()) != env.as_ref()
        && (has_active_dispatch || !env_undone())
    {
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

/// Every record of a task in the order they were opened. The open one is the last.
fn records(task: &Task) -> impl Iterator<Item = &Block> {
    task.past_blocks.iter().chain(&task.block)
}

/// Have everything new in `task` made by who sent it, and nobody else's words changed or put
/// under another question. For the owner nothing needs it.
fn sign(stored: Option<&Task>, task: &mut Task, sender: &Sender) -> Result<(), String> {
    if let Sender::Owner = sender {
        return Ok(());
    }
    let known_events = stored.map_or(0, |stored| stored.history.len());
    for event in &mut task.history[known_events..] {
        event.by = Some(sender.signs(event.by.as_deref().unwrap_or(OWNER)));
    }
    // Each record stays in its place, so one is the same as before by where it stands, and what
    // it is called there only confirms it.
    let mut before: Vec<&Block> = stored.into_iter().flat_map(records).collect();
    let is = |a: &Block, b: &Block| (a.kind, a.round, a.key()) == (b.kind, b.round, b.key());
    if let Some(open) = before.last().filter(|record| record.closed_at.is_none()) {
        // An undo of the block takes it away again.
        let kept = records(task).nth(before.len() - 1);
        if !kept.is_some_and(|kept| is(kept, open)) {
            if open.replies.iter().any(Reply::is_owner) {
                return Err(OWNERS_WORDS.into());
            }
            before.pop();
        }
    }
    if records(task).count() < before.len() {
        return Err(CLOSED_RECORD.into());
    }
    let last = before.len().saturating_sub(1);
    // Where a record stands says whether it is open, and no new one may say otherwise.
    let mut closed = task.past_blocks.iter().skip(last);
    if closed.any(|record| record.closed_at.is_none())
        || task
            .block
            .as_ref()
            .is_some_and(|open| open.closed_at.is_some() || open.closed_by.is_some())
    {
        return Err("an open record is the task's own block, and a closed one is not".into());
    }
    let after = task.past_blocks.iter_mut().chain(&mut task.block);
    for (place, record) in after.enumerate() {
        let known = before.get(place).copied();
        if let Some(known) = known {
            let both_closed = known.closed_at.is_some() && record.closed_at.is_some();
            // Only the last one changes, by closing, by an undo that opens it again, or while
            // it is open.
            if !is(known, record) || ((place < last || both_closed) && known != record) {
                return Err(CLOSED_RECORD.into());
            }
            if !record.replies.starts_with(&known.replies) {
                return Err(OWNERS_WORDS.into());
            }
            let owners = known.by == OWNER || known.replies.iter().any(Reply::is_owner);
            if owners && !says_the_same(known, record) {
                return Err(OWNERS_WORDS.into());
            }
        } else {
            record.by = sender.signs(&record.by);
        }
        if let Some(closer) = &mut record.closed_by {
            if known.and_then(|known| known.closed_by.as_ref()) != Some(closer) {
                *closer = sender.signs(closer);
            }
        }
        let answered = known.map_or(0, |known| known.replies.len());
        for reply in &mut record.replies[answered..] {
            reply.by = sender.signs(&reply.by);
        }
    }
    Ok(())
}

const OWNERS_WORDS: &str =
    "the owner's replies, and what they answer, change only on the board's own machine";
const CLOSED_RECORD: &str = "a closed record changes only on the board's own machine";

/// Whether two states of one record ask the same. How a check went is no part of that.
fn says_the_same(a: &Block, b: &Block) -> bool {
    let checks = |record: &Block| -> Vec<String> {
        let checks = record.checks.iter();
        checks.map(|check| check.text.clone()).collect()
    };
    (&a.why, &a.needs, &a.options, &a.done, &a.next, a.edited_at)
        == (&b.why, &b.needs, &b.options, &b.done, &b.next, b.edited_at)
        && checks(a) == checks(b)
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
        UndoEntry::SetAfter {
            id,
            previous,
            previous_ids,
            ..
        } => was(id, &|task| {
            task.after == *previous && task.after_ids == *previous_ids
        }),
        UndoEntry::SetOn { id, previous, .. } => was(id, &|task| {
            let record = task.block.as_ref();
            record.is_some_and(|record| record.on == *previous)
        }),
        UndoEntry::ProjectTitle { path, previous, .. } => {
            board.project_title(path) == previous.as_deref()
        }
        UndoEntry::SoftDelete { id, .. } => was(id, &|task| !task.soft_deleted),
        // Nothing to put back but what they say themselves.
        UndoEntry::HideAssignee { .. }
        | UndoEntry::ShowAssignee { .. }
        | UndoEntry::Batch { .. } => true,
    })
}

/// `undo` without the entries that would bring back a task that launches by itself with other
/// words than the board has. That is a change like any other, only made later and by the owner's
/// own key.
///
/// The board leaves out an entry that is stale, and which ones are is not known here. So each is
/// judged on every state that the ones above it can leave, whichever of them are undone: alone,
/// after all of them, and after any of them.
fn without_what_arms(
    board: &DomainState,
    changed: &[Task],
    undo: Vec<UndoEntry>,
    sender: &Sender,
) -> Vec<UndoEntry> {
    let known = board.undo_entries();
    let mut reached: HashMap<Uuid, Vec<Task>> = HashMap::new();
    let mut kept = Vec::with_capacity(undo.len());
    'entries: for entry in undo.into_iter().rev() {
        let leaves = entry.leaf_entries();
        let targets: HashSet<Uuid> = entry.targets().into_iter().map(|(id, _)| id).collect();
        // The owner's own entry, for tasks that say what they said.
        let as_it_was =
            known.contains(&entry) && !changed.iter().any(|task| targets.contains(&task.id));
        let mut more: Vec<(Uuid, Vec<Task>)> = Vec::new();
        for id in targets {
            let sent = changed.iter().find(|task| task.id == id);
            let Some(now) = sent.or_else(|| board.get(id)) else {
                continue 'entries;
            };
            let states = reached.entry(id).or_insert_with(|| vec![now.clone()]);
            let mut new: Vec<Task> = Vec::new();
            for state in &*states {
                let mut back = state.clone();
                for leaf in leaves.iter().rev() {
                    if leaf.targets().iter().any(|(target, _)| *target == id) {
                        put_back(&mut back, leaf);
                    }
                }
                if states.contains(&back) || new.contains(&back) {
                    continue;
                }
                if !as_it_was && check_launch(board, board.get(id), &back, sender).is_err() {
                    continue 'entries;
                }
                new.push(back);
            }
            more.push((id, new));
        }
        for (id, new) in more {
            reached.entry(id).or_default().extend(new);
        }
        kept.push(entry);
    }
    kept.reverse();
    kept
}

/// What undoing `leaf` does to whether `task` launches by itself. What its agent would be given
/// stays as it is: an entry that puts that back may be one the board leaves out, and would only
/// make a changed task look unchanged.
fn put_back(task: &mut Task, leaf: &UndoEntry) {
    match leaf {
        UndoEntry::Complete { previous, .. }
        | UndoEntry::Start { previous, .. }
        | UndoEntry::Status { previous, .. } => task.status = *previous,
        UndoEntry::Block { previous, .. } => {
            task.status = *previous;
            task.block = None;
        }
        UndoEntry::Assign {
            previous,
            previous_kind,
            ..
        } => {
            task.assignee.clone_from(previous);
            task.assignee_kind = *previous_kind;
        }
        UndoEntry::SetAfter {
            previous,
            previous_ids,
            ..
        } => {
            task.after.clone_from(previous);
            task.after_ids.clone_from(previous_ids);
        }
        UndoEntry::SetEnv { previous, .. } => task.env.clone_from(previous),
        UndoEntry::SoftDelete { .. } => task.soft_deleted = false,
        UndoEntry::Archive { previous, .. } => task.archived = *previous,
        UndoEntry::Steps { .. }
        | UndoEntry::SetBase { .. }
        | UndoEntry::Artifacts { .. }
        | UndoEntry::EditRecord { .. }
        | UndoEntry::SetOn { .. }
        | UndoEntry::HideAssignee { .. }
        | UndoEntry::ShowAssignee { .. }
        | UndoEntry::ProjectTitle { .. }
        | UndoEntry::Batch { .. } => {}
    }
}

const ARMED_REFUSAL: &str =
    "a ready task whose agent starts by itself is set up only on the board's own machine";

/// Whether `task` on `board` is armed to launch an agent automatically on another machine than
/// `env`.
fn is_armed_elsewhere(board: &DomainState, task: &Task, env: &EnvId) -> bool {
    task.status == HumanStatus::Ready
        && !(task.after.is_empty() && task.after_ids.is_empty())
        && task.agent_assignee().is_some()
        && task.dispatch.is_none()
        && !matches!(board.resolve_target_env(task), TargetEnv::Remote(on) if on == *env)
}

/// Whether `stored` and `task` carry identical launch-facing content: every field that decides
/// whether, where, or with what prompt an auto-launched agent runs.
fn same_launch_inputs(stored: &Task, task: &Task) -> bool {
    (!stored.archived || task.archived)
        && (!stored.soft_deleted || task.soft_deleted)
        && (stored.status, &stored.after, &stored.after_ids)
            == (task.status, &task.after, &task.after_ids)
        && (&stored.assignee, &stored.base) == (&task.assignee, &task.base)
        && (&stored.title, &stored.notes, &stored.steps, &stored.scope)
            == (&task.title, &task.notes, &task.steps, &task.scope)
        && (
            stored.assignee_kind,
            &stored.env,
            &stored.artifacts,
            &stored.block,
            &stored.past_blocks,
        ) == (
            task.assignee_kind,
            &task.env,
            &task.artifacts,
            &task.block,
            &task.past_blocks,
        )
}

/// Whether unarchiving `key` could make a task in it live and armed on another machine, either at
/// once or after undoing any entry on the board or in `undo`.
fn unarchive_exposes_armed(
    board: &DomainState,
    changed: &[Task],
    undo: &[UndoEntry],
    key: &str,
    env: &EnvId,
) -> bool {
    let in_project = |task: &Task| matches!(&task.scope, TaskScope::Project { path } if paths_equivalent(path, key));
    let live_armed =
        |task: &Task| !task.soft_deleted && !task.archived && is_armed_elsewhere(board, task, env);
    let entries: Vec<&UndoEntry> = board.undo_entries().iter().chain(undo.iter()).collect();
    for stored in board.tasks() {
        let now = changed
            .iter()
            .find(|task| task.id == stored.id)
            .unwrap_or(stored.as_ref());
        if !in_project(now) && !in_project(stored) {
            continue;
        }
        if live_armed(now) {
            return true;
        }
        let mut states = vec![now.clone()];
        for entry in entries.iter().rev() {
            let leaves = entry.leaf_entries();
            if !entry.targets().iter().any(|(id, _)| *id == stored.id) {
                continue;
            }
            let mut new = Vec::new();
            for state in &states {
                let mut back = state.clone();
                for leaf in leaves.iter().rev() {
                    if leaf
                        .targets()
                        .iter()
                        .any(|(target, _)| *target == stored.id)
                    {
                        put_back(&mut back, leaf);
                    }
                }
                if states.contains(&back) || new.contains(&back) {
                    continue;
                }
                if live_armed(&back) {
                    return true;
                }
                new.push(back);
            }
            states.extend(new);
        }
    }
    false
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
    if is_armed_elsewhere(board, task, env)
        && !stored.is_some_and(|stored| same_launch_inputs(stored, task))
    {
        return Err(ARMED_REFUSAL.into());
    }
    Ok(())
}

/// Refuse any relayed CLI change from `env` that touches a task armed to launch on another
/// machine, or leaves one armed with changed launch inputs.
pub(crate) fn check_relayed_armed(
    before: &DomainState,
    after: &DomainState,
    env: &EnvId,
) -> Result<(), String> {
    for task in after.tasks() {
        let stored = before.get(task.id);
        if stored == Some(task.as_ref()) {
            continue;
        }
        if stored.is_some_and(|stored| is_armed_elsewhere(before, stored, env)) {
            return Err(ARMED_REFUSAL.into());
        }
        if is_armed_elsewhere(after, task, env)
            && !stored.is_some_and(|stored| same_launch_inputs(stored, task))
        {
            return Err(ARMED_REFUSAL.into());
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests;
