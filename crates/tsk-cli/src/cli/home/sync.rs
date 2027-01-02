//! What waits on this machine for its Home, and what a person decides where Home did not take it:
//! `tsk sync`, and the card on an open board.
//!
//! Every text that was made here can be read here until somebody says that it is to go. A choice
//! only says on what a change is made, or that it goes: whether it may be made is Home's to say,
//! each time it comes.

use std::collections::{BTreeMap, BTreeSet};
use std::path::{Path, PathBuf};
use std::time::SystemTime;

use serde_json::{json, Map, Value};
use uuid::Uuid;

use super::offline::{conflict_of, is_about, touched_by, view_of, Keeper, Sent, CONFLICT};
use super::place::Launch;
use super::route::{route, Needs};
use super::words::HomeWords;
use super::{everywhere, name_of, Client, Failure, HomeError, ANSWER};
use crate::cli::args::ArgCursor;
use crate::cli::serve::rpc::can_be_sent;
use crate::cli::serve::rpc::change::{ArtifactChange, Change, Changes, TaskRef};
use crate::cli::serve::rpc::merge::{added, on_record_of, told, Field, TaskBase};
use crate::cli::{common, presenter, CliOutput};
use crate::homes::{self, ClientRoot, ResolvedHome};
use crate::spool::{
    change_waiting, note_retry, read_all_waiting, Link, QueuedChange, SetAside, Spool,
};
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
    /// Which Home it is for, or that it is for all of them.
    pub homes: HomeWords,
    pub help: bool,
}

impl FlagSync {
    /// Whether anything goes to Home.
    pub(super) fn asks_home(&self) -> bool {
        self.asked != Asked::Status
    }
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
        if cursor.take_home()? {
            continue;
        }
        let chosen = match word {
            "--json" => {
                parsed.json = true;
                None
            }
            "--all-homes" => {
                cursor.homes.all = true;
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
    parsed.homes = cursor.homes;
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
    if parsed.homes.all && parsed.homes.flag.is_some() {
        return Err("--all-homes cannot be used with --home".into());
    }
    if parsed.homes.all && matches!(parsed.asked, Asked::Resolve(..)) {
        return Err(
            "--all-homes does not go with sync resolve: each Home has its own numbers".into(),
        );
    }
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
    pub is_in_conflict: bool,
    /// What Home has there, when it is in conflict and Home has the task.
    pub(crate) home: Option<Value>,
    pub home_told: Option<String>,
}

impl Said {
    pub fn field(&self) -> &'static str {
        self.field.word()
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
    /// Whether it is in a conflict that [`Choice::KeepMine`] settles. One that was refused is sent
    /// again by itself: it may be in a conflict by then that nobody was shown.
    pub can_keep_mine: bool,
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
pub(in crate::cli) struct Deaf;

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
pub fn run(input: &FlagSync) -> CliOutput {
    let root = ClientRoot::new(common::state_dir_or_default(input.state_dir.clone()));
    let pin = homes::pinned();
    if input.homes.all {
        return everywhere::sync(&root, input, pin.as_deref());
    }
    let needs = match input.asked {
        // Two Homes may each have a change by that number.
        Asked::Resolve(..) => {
            Needs::Said("each numbers its own changes: say which one it is with --home <name>")
        }
        Asked::Send | Asked::Status => Needs::Any,
    };
    let routed = route(&root, &input.homes, pin.as_deref(), Launch::here(), needs);
    let done = routed.map_err(|why| Failure::from(HomeError::from(why)));
    let done = done.and_then(|routed| {
        let routed = routed.ok_or_else(|| {
            refused(
                "not-joined",
                "this machine works on a board of its own: nothing waits to be sent",
            )
        })?;
        run_at(&routed.home, input)
    });
    match done {
        Ok(report) => presenter::synced(&report, input.json, input.asks_home()),
        Err(failure) => presenter::home_failed("sync", &failure),
    }
}

/// [`run`], with `home`.
pub(super) fn run_at(home: &ResolvedHome, input: &FlagSync) -> Result<Report, Failure> {
    let (state_dir, credentials) = (home.home_dir.clone(), home.credentials.clone());
    let keeper = Keeper::new(&state_dir, &credentials);
    let name = name_of(&credentials);
    let mut dropped = None;
    if let Asked::Resolve(seq, choice) = input.asked {
        dropped = keeper.resolve(seq, choice, None)?;
    }
    let mut sent = Sent::default();
    let mut held_up = None;
    if input.asks_home() {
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

pub(super) fn code_of(failure: &Failure) -> (String, String) {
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
    let kept = spool.outbox.undelivered();
    let waiting = kept.map(|it| waiting(&as_known(&spool, it), &names));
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

/// `entry` as it is told: what Home said to it before says nothing while it may be there by now.
fn as_known(spool: &Spool, entry: &QueuedChange) -> QueuedChange {
    QueuedChange {
        stopped: spool.stopped(entry).cloned(),
        ..entry.clone()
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
                is_in_conflict: both.is_some(),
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
        can_keep_mine: conflict.is_some() && can_keep_mine(queued),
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
        (task.checkout.is_some(), Field::Checkout),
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
        spool.stopped(first)?;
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
                let is_stopped = spool.stopped(&entries[at]).is_some();
                let may_go = ended && choice != Choice::KeepMine;
                if !(is_stopped || may_go) {
                    return Err(refused(
                        "not-stopped",
                        match entries[at].stopped {
                            None => format!(
                                "change #{seq} still has its turn; there is nothing to decide"
                            ),
                            Some(_) => format!(
                                "change #{seq} was sent again and may be on the board by now; tsk sync asks for it"
                            ),
                        },
                    ));
                }
                let now = || waiting(&as_known(&spool, &entries[at]), &names);
                if shown.is_some_and(|shown| *shown != now()) {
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
            let resolved = resolved?.unwrap_or_else(|| {
                Err(refused(
                    "not-joined",
                    "this machine joined another Home meanwhile",
                ))
            })?;
            // The one it was about may be gone. What is left of a note only holds up more than it
            // has to.
            let _ = note_retry(self.state_dir(), self.link(), None);
            Ok(resolved)
        })
    }
}

/// Whether [`Choice::KeepMine`] settles the conflict that `queued` was in last, also when Home has
/// refused it for something else since.
pub(super) fn can_keep_mine(queued: &QueuedChange) -> bool {
    let mut tried = queued.clone();
    if let Some(stopped) = &mut tried.stopped {
        stopped.code = CONFLICT.into();
    }
    keep_mine(&mut tried).is_ok()
}

/// What is taken from Home beside the parts in conflict. An agent starts by these, and two halves of
/// them would look like a task whose agent does.
const STARTS: [Field; 3] = [Field::Status, Field::After, Field::Assignee];

/// Have `queued` made on what Home has now of the parts in conflict, or refuse where that says
/// something else than it was meant to. Home compares again: what is changed there after this is
/// another conflict.
///
/// The other parts stay as they were. Nobody was asked about them, and what others add to a long
/// task there would make this change too long to be sent.
fn keep_mine(queued: &mut QueuedChange) -> Result<(), Failure> {
    let cannot = |why: String| Err(refused("cannot-keep-mine", why));
    let Some(conflict) = conflict_of(queued) else {
        // Refused for what it is. It is sent as it was, and Home says whether it takes it by now.
        queued.stopped = None;
        return Ok(());
    };
    let unreadable = |_| refused("protocol-mismatch", "another tsk kept this change");
    let mut changes: Changes = serde_json::from_value(queued.change.clone()).map_err(unreadable)?;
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
        let is_it = is_about(queued, home.id);
        let touched = touched_by(queued).remove(&home.id).unwrap_or_default();
        let mut found = false;
        for base in &mut queued.base {
            let Ok(mut before) = serde_json::from_value::<TaskBase>(base.clone()) else {
                continue;
            };
            if before.id != home.id {
                continue;
            }
            let mut fields = theirs.fields.iter();
            if fields.all(|field| home.same(*field, &before, |_| None)) {
                // Not for what someone changed on this task: it would be the very same again.
                return cannot(format!("Home cannot make it: {}", conflict.why));
            }
            if theirs.fields.contains(&Field::Block) {
                let Some(moved) = on_record_of(&changes, &is_it, &before, home) else {
                    return cannot(
                        "it is about a block or review that is another one by now; copy what you need, then --drop"
                            .into(),
                    );
                };
                changes = moved;
            }
            let taken: BTreeSet<Field> = theirs.fields.iter().copied().chain(STARTS).collect();
            for task in &mut queued.tasks {
                show_the_rest(task, taken.difference(&touched), &before, home);
            }
            for field in taken {
                before.take(field, home);
            }
            *base = json!(before);
            found = true;
        }
        if !found {
            return cannot("nothing says what it was made on".into());
        }
    }
    let bases = queued.base.iter().cloned().map(serde_json::from_value);
    let bases: Vec<TaskBase> = bases.collect::<Result<_, _>>().map_err(unreadable)?;
    if !can_be_sent(&bases, &changes) {
        return cannot(
            "it is too long to be sent with what Home has now; copy what you need, then --drop"
                .into(),
        );
    }
    queued.change = json!(changes);
    queued.stopped = None;
    Ok(())
}

/// Have `task`, which was made of `before`, show what `home` has of `fields`, which it says nothing
/// about: it is made on that now, and the board that is kept here would show the old text again.
fn show_the_rest<'a>(
    task: &mut Value,
    fields: impl Iterator<Item = &'a Field>,
    before: &TaskBase,
    home: &TaskBase,
) {
    let Some(mut view) = view_of(task).filter(|view| view.id == home.id) else {
        return;
    };
    let here = TaskBase::of(&view);
    let mut moved = false;
    for field in fields.copied() {
        let same = |one: &TaskBase| one.same(field, before, |_| None);
        // What is another one here without a word of it came with something else that was said.
        if same(&here) && !same(home) {
            home.put(field, &mut view);
            moved = true;
        }
    }
    if moved {
        // An open board would take it for the task that it has.
        view.revision = Uuid::new_v4();
        *task = json!(view);
    }
}

impl Waiting {
    pub(crate) fn json(&self) -> Value {
        let (state, code, message) = match &self.standing {
            Standing::Waiting => ("waiting", None, None),
            Standing::Conflict(why) => ("conflict", Some(CONFLICT), Some(why)),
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
            "can_keep_mine": self.can_keep_mine,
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
        let both = self.said.iter().filter(|said| said.is_in_conflict);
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
