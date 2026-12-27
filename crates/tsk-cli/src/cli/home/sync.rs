//! What waits on this machine for its Home, and what a person decides where Home did not take it:
//! `tsk sync`, and the card on an open board.
//!
//! Every text that was made here can be read here until somebody says that it is to go. A choice
//! only says on what a change is made, or that it goes: whether it may be made is Home's to say,
//! each time it comes.

use std::collections::BTreeMap;
use std::path::{Path, PathBuf};
use std::time::SystemTime;

use serde_json::{json, Map, Value};
use uuid::Uuid;

use super::offline::{conflict_of, touched_by, view_of, Keeper, Sent};
use super::{joined, name_of, Client, Failure, ANSWER};
use crate::cli::args::ArgCursor;
use crate::cli::common;
use crate::cli::serve::rpc::change::{ArtifactChange, Change, Changes, TaskRef};
use crate::cli::serve::rpc::merge::{added, is_record, told, Field, TaskBase};
use crate::spool::{change_waiting, read_all_waiting, Link, QueuedChange, SetAside, Spool};
use crate::transport::{Handler, Peer, RpcError};

/// What is to become of a change that Home did not take.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Choice {
    /// Make it on what Home has now.
    KeepMine,
    /// Leave everything as Home has it: the change goes.
    KeepHome,
    /// The same, for one that is in no conflict.
    Drop,
}

/// What `tsk sync` was asked for.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub enum Asked {
    /// Send what waits, and say what is left.
    #[default]
    Send,
    /// Only say it. Home is not asked.
    Status,
    Resolve(u64, Choice),
}

/// Parsed `tsk sync` input.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct FlagSync {
    pub asked: Asked,
    pub json: bool,
    pub state_dir: Option<PathBuf>,
    pub help: bool,
}

/// Parse `tsk sync` arguments, including argv0.
pub fn parse(args: &[String]) -> Result<FlagSync, String> {
    let mut cursor = ArgCursor::for_verb(args, "sync")?;
    let mut parsed = FlagSync::default();
    let (mut words, mut choice) = (Vec::new(), None);
    while let Some(word) = cursor.peek() {
        if let Some(dir) = cursor.take_state_dir()? {
            parsed.state_dir = Some(dir);
            continue;
        }
        let chosen = match word {
            "--json" => {
                parsed.json = true;
                None
            }
            "--help" => {
                parsed.help = true;
                None
            }
            "--keep-mine" => Some(Choice::KeepMine),
            "--keep-home" => Some(Choice::KeepHome),
            "--drop" => Some(Choice::Drop),
            flag if flag.starts_with('-') => return Err(format!("unknown sync argument {flag}")),
            word => {
                words.push(word);
                None
            }
        };
        if chosen.is_some_and(|chosen| choice.replace(chosen).is_some()) {
            return Err("sync resolve takes one of --keep-mine, --keep-home and --drop".into());
        }
        cursor.advance();
    }
    if parsed.help {
        return Ok(parsed);
    }
    parsed.asked = match (words.as_slice(), choice) {
        ([], None) => Asked::Send,
        (["status"], None) => Asked::Status,
        (["resolve", seq], Some(choice)) => {
            let seq = seq.strip_prefix('#').unwrap_or(seq);
            let seq = seq.parse().ok().filter(|seq| *seq > 0);
            let seq =
                seq.ok_or("sync resolve takes the number of a change, as sync status has it")?;
            Asked::Resolve(seq, choice)
        }
        (["resolve", ..], None) => {
            return Err("sync resolve needs --keep-mine, --keep-home or --drop".into())
        }
        (["resolve"], Some(_)) => return Err("sync resolve needs the number of a change".into()),
        (_, Some(_)) => return Err("that goes with sync resolve <number>".into()),
        _ => return Err("sync takes status, or resolve <number>".into()),
    };
    Ok(parsed)
}

/// One part of a task that a change says something new about.
#[derive(Debug, Clone, PartialEq)]
pub struct Said {
    pub(crate) field: Field,
    /// What it was as the change was made. Absent for a new task.
    pub(crate) base: Option<Value>,
    pub(crate) mine: Value,
    /// The same, for people.
    pub mine_told: String,
    /// What Home has there, when both sides changed it.
    pub(crate) home: Option<Value>,
    pub home_told: Option<String>,
}

impl Said {
    pub fn field(&self) -> &'static str {
        self.field.word()
    }

    /// Whether both sides changed it, or Home has nothing to compare it with any more.
    pub fn is_in_conflict(&self) -> bool {
        self.home_told.is_some()
    }
}

/// A task of a waiting change.
#[derive(Debug, Clone, PartialEq)]
pub struct About {
    pub id: Uuid,
    /// `T3`, or the name it has here until Home numbers it.
    pub name: String,
    pub title: String,
    pub said: Vec<Said>,
    /// What it attaches or takes away.
    pub artifacts: Vec<String>,
    /// Home has it no more, or not for this device.
    pub gone: bool,
}

/// How a change is doing.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Standing {
    /// It has its turn once Home is there and those before it are done with.
    Waiting,
    /// Someone else changed the same.
    Conflict(String),
    /// Home does not take it: a code, and why.
    Refused(String, String),
}

/// A change that waits.
#[derive(Debug, Clone, PartialEq)]
pub struct Waiting {
    pub seq: u64,
    pub operation_id: Uuid,
    pub at: SystemTime,
    pub standing: Standing,
    pub about: Vec<About>,
}

/// Changes that were made for a board this machine no longer works on.
#[derive(Debug, Clone, PartialEq)]
pub struct Aside {
    pub file: String,
    /// Which board, and the changes, or why that cannot be read.
    pub changes: Result<(Link, Vec<Waiting>), String>,
}

/// All that `tsk sync` has to say.
#[derive(Debug, Clone, PartialEq)]
pub struct Report {
    /// What people call Home.
    pub home: String,
    /// What was sent, and the numbers that tasks got.
    pub sent: usize,
    pub named: Vec<(String, u64)>,
    /// What went by a choice: all that it said.
    pub dropped: Option<Waiting>,
    /// Why nothing more was sent, when that is not the first change's fault.
    pub held_up: Option<(String, String)>,
    pub waiting: Vec<Waiting>,
    pub aside: Vec<Aside>,
}

impl Report {
    /// Whether anything is left that Home would have had by now.
    pub fn is_stuck(&self) -> bool {
        let first = self.waiting.first();
        self.held_up.is_some() || first.is_some_and(|first| first.standing != Standing::Waiting)
    }
}

/// Nothing on this machine is Home's to ask for.
#[derive(Clone)]
struct Deaf;

impl Handler for Deaf {
    fn request(&self, _: &Peer, method: &str, _: Value) -> Result<Value, RpcError> {
        Err(RpcError::unknown_method(method))
    }

    fn notification(&self, _: &Peer, _: &str, _: Value) {}
}

fn refused(code: &str, message: impl Into<String>) -> Failure {
    Failure::Refused {
        code: code.into(),
        message: message.into(),
    }
}

/// Do what `tsk sync` was asked for.
pub fn run(input: &FlagSync) -> Result<Report, Failure> {
    let state_dir = common::state_dir_or_default(input.state_dir.clone());
    let credentials = joined(&state_dir)?.ok_or_else(|| {
        refused(
            "not-joined",
            "this machine works on a board of its own: nothing waits to be sent",
        )
    })?;
    let keeper = Keeper::new(&state_dir, &credentials);
    let name = name_of(&credentials);
    let mut dropped = None;
    if let Asked::Resolve(seq, choice) = input.asked {
        dropped = keeper.resolve(seq, choice, None)?;
    }
    let mut sent = Sent::default();
    let mut held_up = None;
    if input.asked != Asked::Status {
        let opened = Client::open(&credentials, Deaf).map_err(Failure::from);
        let done = opened.and_then(|client| {
            keeper.entered();
            sent = keeper.send_waiting(&client, ANSWER)?;
            if !sent.stopped {
                held_up = sent.stuck.take().map(|(_, why)| ("not-taken".into(), why));
            }
            keeper.board(&client, ANSWER)
        });
        if let Err(failure) = done.map_err(|failure| keeper.heard(failure)) {
            held_up = Some(code_of(&failure));
        }
    }
    let mut report = report(&state_dir, &name)?;
    if held_up.is_some() {
        report.held_up = held_up;
    }
    report.sent = sent.count;
    report.named = sent.named;
    report.dropped = dropped;
    Ok(report)
}

fn code_of(failure: &Failure) -> (String, String) {
    let code = match failure {
        Failure::Away(_) => "home-unreachable",
        Failure::Refused { code, .. } => code,
        Failure::Unanswered(_) => "no-answer",
    };
    (code.to_string(), failure.message().to_string())
}

/// What waits in `state_dir`, for a Home that people call `name`. It is there to be read whatever
/// Home said last.
fn report(state_dir: &Path, name: &str) -> Result<Report, Failure> {
    let (spool, aside) = read_all_waiting(state_dir)?
        .ok_or_else(|| refused("not-joined", "this machine left its Home meanwhile"))?;
    let names = names(&spool);
    let waiting = spool.outbox.undelivered().map(|it| waiting(it, &names));
    let refusal = spool.refusal.as_ref();
    Ok(Report {
        home: name.to_string(),
        sent: 0,
        named: Vec::new(),
        dropped: None,
        held_up: refusal.map(|refusal| (refusal.code.clone(), refusal.message.clone())),
        waiting: waiting.collect(),
        aside: aside.into_iter().map(set_aside).collect(),
    })
}

fn set_aside(aside: SetAside) -> Aside {
    let nothing = BTreeMap::new();
    let changes = aside.changes.map(|(link, changes)| {
        let changes = changes.iter().map(|it| waiting(it, &nothing));
        (link, changes.collect())
    });
    Aside {
        file: aside.file,
        changes,
    }
}

/// What tasks without a number are called here.
fn names(spool: &Spool) -> BTreeMap<Uuid, String> {
    let named = spool.aliases.iter();
    named
        .map(|(name, alias)| (alias.id, name.clone()))
        .collect()
}

/// `queued`, as it is told.
fn waiting(queued: &QueuedChange, names: &BTreeMap<Uuid, String>) -> Waiting {
    let conflict = conflict_of(queued);
    let touched = touched_by(queued);
    let changes = serde_json::from_value::<Changes>(queued.change.clone());
    let changes = changes.unwrap_or(Changes {
        agent: None,
        expect: BTreeMap::new(),
        changes: Vec::new(),
    });
    let new = added(&changes);
    let bases: Vec<TaskBase> = {
        let bases = queued.base.iter().cloned().map(serde_json::from_value);
        bases.filter_map(Result::ok).collect()
    };
    let name = |id: Uuid| {
        let known = names.get(&id).cloned();
        known.unwrap_or_else(|| "a new task".into())
    };
    let about = queued.tasks.iter().filter_map(view_of).filter_map(|task| {
        let mine = TaskBase::of(&task);
        let base = bases.iter().find(|base| base.id == task.id);
        let is_it = |of: &TaskRef| match of {
            TaskRef::Id(id) => *id == task.id,
            TaskRef::Number(number) => task.number == Some(*number),
        };
        let artifacts = changes
            .changes
            .iter()
            .filter_map(|change| artifact(change, is_it));
        let artifacts: Vec<String> = artifacts.flatten().collect();
        let theirs = conflict.iter().flat_map(|conflict| &conflict.tasks);
        let theirs = theirs.into_iter().find(|theirs| theirs.id == task.id);
        let is_new = new.contains(&task.id);
        let fields: Vec<Field> = match (is_new, touched.get(&task.id)) {
            (true, _) => said_of_new(&mine),
            (false, Some(fields)) => fields.iter().copied().collect(),
            // A task that another one's completion started. Nobody said anything about it.
            (false, None) => return None,
        };
        let more = theirs.map_or(&[][..], |theirs| &theirs.fields);
        let more = more
            .iter()
            .filter(|it| **it != Field::Task && !fields.contains(it));
        let all: Vec<Field> = fields.iter().chain(more).copied().collect();
        let said = all.into_iter().map(|field| {
            let both = theirs.filter(|theirs| theirs.fields.contains(&field));
            let home = both.and_then(|theirs| theirs.home.as_ref());
            Said {
                field,
                base: base.map(|base| base.value(field)),
                mine: mine.value(field),
                mine_told: told(&mine, field, name),
                home: home.map(|home| home.value(field)),
                home_told: home.map(|home| told(home, field, name)),
            }
        });
        Some(About {
            id: task.id,
            name: match task.number {
                Some(number) => format!("T{number}"),
                None => name(task.id),
            },
            title: task.title.clone(),
            said: said.collect(),
            artifacts,
            gone: theirs.is_some_and(|theirs| theirs.fields.contains(&Field::Task)),
        })
    });
    let standing = match &queued.stopped {
        None => Standing::Waiting,
        Some(stopped) if conflict.is_some() => Standing::Conflict(stopped.message.clone()),
        Some(stopped) => Standing::Refused(stopped.code.clone(), stopped.message.clone()),
    };
    Waiting {
        seq: queued.seq,
        operation_id: queued.operation_id,
        at: queued.at,
        standing,
        about: about.collect(),
    }
}

/// The parts of a new task that say something.
fn said_of_new(task: &TaskBase) -> Vec<Field> {
    let said = [
        (true, Field::Title),
        (true, Field::Status),
        (task.block.is_some(), Field::Block),
        (task.notes.is_some(), Field::Notes),
        (!task.steps.is_empty(), Field::Steps),
        (
            !(task.after.is_empty() && task.after_ids.is_empty()),
            Field::After,
        ),
        (task.assignee.is_some(), Field::Assignee),
        (task.base.is_some(), Field::Base),
        (task.machine.is_some(), Field::Env),
        (task.project.is_some(), Field::Project),
        (task.thread.is_some(), Field::Thread),
        (task.due.is_some(), Field::Due),
        (task.archived, Field::Archived),
    ];
    let said = said.into_iter();
    said.filter_map(|(is_said, field)| is_said.then_some(field))
        .collect()
}

/// What `change` attaches to a task that `is_it`, or takes from it.
fn artifact(change: &Change, is_it: impl Fn(&TaskRef) -> bool) -> Option<Vec<String>> {
    match change {
        Change::Artifact(change) if is_it(&change.task) => Some(vec![match &change.artifact {
            ArtifactChange::Add { target, .. } => format!("attach {target}"),
            ArtifactChange::Remove { target, .. } => format!("take away {target}"),
        }]),
        Change::Status(set) if is_it(&set.task) => {
            let words = set.words.as_ref()?;
            let with = words.artifacts.iter();
            Some(with.map(|target| format!("attach {target}")).collect())
        }
        _ => None,
    }
}

impl Keeper {
    /// The first change that Home did not take, for whoever is to settle it.
    pub(super) fn to_settle(&self) -> Option<Waiting> {
        let spool = self.spool().ok()?;
        let first = spool.outbox.undelivered().next()?;
        first.stopped.as_ref()?;
        Some(waiting(first, &names(&spool)))
    }

    /// Have what waits as `seq` go by `choice`. Only for one that Home did not take: any other may
    /// be there already. `shown` is what a person saw of it as they chose, where that may be old by
    /// now: nothing is decided on anything else. Gives back what was dropped.
    pub(crate) fn resolve(
        &self,
        seq: u64,
        choice: Choice,
        shown: Option<&Waiting>,
    ) -> Result<Option<Waiting>, Failure> {
        self.alone(|| {
            let spool = self.spool()?;
            let names = names(&spool);
            let ended = spool.refusal.is_some();
            let resolved = change_waiting(self.state_dir(), self.link(), |entries| {
                let at = entries.iter().position(|entry| entry.seq == seq);
                let at = at.ok_or_else(|| {
                    let why = format!("no change #{seq} waits; tsk sync status lists them");
                    refused("unknown-change", why)
                })?;
                if entries[at].stopped.is_none() && !(ended && choice != Choice::KeepMine) {
                    let why =
                        format!("change #{seq} still has its turn; there is nothing to decide");
                    return Err(refused("not-stopped", why));
                }
                if shown.is_some_and(|shown| *shown != waiting(&entries[at], &names)) {
                    let why = format!("change #{seq} is in another conflict by now; look again");
                    return Err(refused("sync-changed", why));
                }
                match choice {
                    Choice::KeepMine => keep_mine(&mut entries[at]).map(|()| None),
                    Choice::KeepHome | Choice::Drop => {
                        Ok(Some(waiting(&entries.remove(at), &names)))
                    }
                }
            });
            resolved?.unwrap_or_else(|| {
                Err(refused(
                    "not-joined",
                    "this machine joined another Home meanwhile",
                ))
            })
        })
    }
}

/// Have `queued` made on its tasks as Home has them now, or refuse where that says something else
/// than it was meant to. Home compares again: what is changed there after this is another conflict.
fn keep_mine(queued: &mut QueuedChange) -> Result<(), Failure> {
    let cannot = |why: String| Err(refused("cannot-keep-mine", why));
    let Some(conflict) = conflict_of(queued) else {
        // Refused for what it is. It is sent as it was, and Home says whether it takes it by now.
        queued.stopped = None;
        return Ok(());
    };
    let unreadable = |_| refused("protocol-mismatch", "another tsk kept this change");
    let changes: Changes = serde_json::from_value(queued.change.clone()).map_err(unreadable)?;
    let new = added(&changes);
    for theirs in &conflict.tasks {
        if theirs.fields.contains(&Field::Task) {
            return Err(refused(
                "task-deleted",
                "its task is not on the board any more, and is not brought back; copy what you need, then --drop",
            ));
        }
        if new.contains(&theirs.id) {
            return cannot(match &theirs.home {
                None => format!("Home cannot add it: {}", conflict.why),
                Some(_) => "the task is on the board already; edit it there, then --drop".into(),
            });
        }
        let Some(home) = &theirs.home else { continue };
        let mut found = false;
        for base in &mut queued.base {
            let Ok(before) = serde_json::from_value::<TaskBase>(base.clone()) else {
                continue;
            };
            if before.id != home.id {
                continue;
            }
            if !is_about_the_same_record(&changes, &before, home) {
                return cannot(
                    "it is about a block or review that is another one by now; copy what you need, then --drop"
                        .into(),
                );
            }
            *base = json!(home);
            found = true;
        }
        if !found {
            return cannot("nothing says what it was made on".into());
        }
    }
    queued.stopped = None;
    Ok(())
}

/// Whether what `changes` say of the open record of the task `before` says the same of the one that
/// `home` has open: ticks and replies go by their place on it.
fn is_about_the_same_record(changes: &Changes, before: &TaskBase, home: &TaskBase) -> bool {
    let is_it = |of: TaskRef| match of {
        TaskRef::Id(id) => id == before.id,
        TaskRef::Number(_) => true,
    };
    for change in &changes.changes {
        let (ticks, replies) = match change {
            // What comes after it is said of the record that it opens.
            Change::Status(set) if is_it(set.task) => return true,
            Change::Checks(checks) if is_it(checks.task) => (true, false),
            Change::EditReply(edit) if is_it(edit.task) => (false, true),
            Change::DeleteReply(old) if is_it(old.task) => (false, true),
            Change::Reply(reply) if is_it(reply.task) => (false, false),
            Change::Edit(edit) if is_it(edit.task) && edit.on.is_some() => (false, false),
            _ => continue,
        };
        let (Some(was), Some(now)) = (&before.block, &home.block) else {
            return false;
        };
        let texts = |of: &crate::domain::Block| -> Vec<String> {
            of.checks.iter().map(|check| check.text.clone()).collect()
        };
        let ids = |of: &crate::domain::Block| -> Vec<Option<Uuid>> {
            of.replies.iter().map(|reply| reply.id).collect()
        };
        if !is_record(was, now)
            || ticks && texts(was) != texts(now)
            || replies && !ids(now).starts_with(&ids(was))
        {
            return false;
        }
    }
    true
}

impl Waiting {
    pub(crate) fn json(&self) -> Value {
        let (state, code, message) = match &self.standing {
            Standing::Waiting => ("waiting", None, None),
            Standing::Conflict(why) => ("conflict", Some(super::offline::CONFLICT), Some(why)),
            Standing::Refused(code, why) => ("refused", Some(code.as_str()), Some(why)),
        };
        let at = self.at.duration_since(SystemTime::UNIX_EPOCH);
        let at = at.unwrap_or_default();
        json!({
            "seq": self.seq,
            "operation_id": self.operation_id,
            "at": [at.as_secs(), at.subsec_nanos()],
            "state": state,
            "code": code,
            "message": message,
            "tasks": self.about.iter().map(About::json).collect::<Vec<_>>(),
        })
    }
}

impl About {
    fn json(&self) -> Value {
        let mine = self.said.iter();
        let mine: Map<String, Value> = mine
            .map(|said| (said.field().to_string(), said.mine.clone()))
            .collect();
        let both = self.said.iter().filter(|said| said.is_in_conflict());
        let both = both.map(|said| {
            json!({
                "field": said.field(),
                "base": said.base,
                "mine": said.mine,
                "home": said.home,
            })
        });
        json!({
            "id": self.id,
            "name": self.name,
            "title": self.title,
            "gone": self.gone,
            "mine": mine,
            "artifacts": self.artifacts,
            "conflicts": both.collect::<Vec<_>>(),
        })
    }
}

impl Report {
    pub(crate) fn json(&self) -> Value {
        let held_up = self.held_up.as_ref();
        let named = self.named.iter();
        let named = named.map(|(name, number)| json!({ "name": name, "number": number }));
        let aside = self.aside.iter().map(|aside| match &aside.changes {
            Ok((link, changes)) => json!({
                "file": aside.file,
                "home_id": link.home_id,
                "board_generation": link.board_generation,
                "device_id": link.device_id,
                "error": null,
                "changes": changes.iter().map(Waiting::json).collect::<Vec<_>>(),
            }),
            Err(why) => json!({ "file": aside.file, "error": why, "changes": [] }),
        });
        json!({
            "home": self.home,
            "sent": self.sent,
            "named": named.collect::<Vec<_>>(),
            "dropped": self.dropped.as_ref().map(Waiting::json),
            "error": held_up.map(|(code, message)| json!({ "code": code, "message": message })),
            "waiting": self.waiting.iter().map(Waiting::json).collect::<Vec<_>>(),
            "set_aside": aside.collect::<Vec<_>>(),
        })
    }
}
