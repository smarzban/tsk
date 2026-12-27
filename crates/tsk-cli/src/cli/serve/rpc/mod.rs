//! What a paired device may ask of the board, however it got here. Everything goes through
//! [`Board::answer`], and every change through [`Board::change`], or [`Board::replay`] for one that
//! waited while Home was away; whatever is not named in [`Operation`] is refused.
//!
//! Who asks is a [`Caller`]: the device that proved itself, and the board it proved itself to. Its
//! role is read from the registry each time, before anything is done and again under the locks of
//! the save. What it says of itself decides nothing.

use std::collections::{BTreeMap, HashSet};
use std::hash::{DefaultHasher, Hash, Hasher};
use std::io;
use std::sync::{Mutex, PoisonError};
use std::time::{Duration, Instant};

use serde::{Deserialize, Serialize};
use serde_json::{json, Value};
use uuid::Uuid;

#[cfg(test)]
use super::link::Point;
use super::link::{restored, Board};
use crate::agents::{AgentProfiles, ConfigDocument};
use crate::delivery::record_dismissed_notices;
use crate::device::Role;
use crate::devices::Device;
use crate::dispatch::exec::{home_router, BaseAt, BaseWord};
use crate::dispatch::{release_on_a_copy, save_releasing_elsewhere, SavedElsewhere};
use crate::domain::{
    acting_as, normalize_thread, with_owner_name, Admission, AppliedChange, DomainState, EnvId,
    OperationId, StoreSignature, TaskScope, OWNER,
};
use crate::git_base::is_valid_branch_ref;
use crate::spool::number_copy;
use crate::store::StoreError;
use crate::transport::{Connection, Home, RpcError, MAX_FRAME};

mod apply;
pub(in crate::cli) mod change;
mod judge;
mod live;
pub(in crate::cli) mod merge;
pub(in crate::cli) mod view;

use apply::{Maker, Target};
use change::{repeats, Change, Changes, Replay, TaskRef, MAX_BASE_ITEMS, MAX_CHANGES, MAX_ITEMS};
pub(super) use live::Live;
use merge::{added, merge, touches, Conflict, Stop, TaskBase};
use view::{Beside, BoardView, DeviceView, PresentView, ReleasedView, Seen, TaskView, Viewer};

/// Told to a device that watches: the board is another one than it was told of last.
pub(in crate::cli) const BOARD_CHANGED: &str = "board-changed";

/// How long a change waits for the registry of devices.
const REGISTRY_WAIT: Duration = Duration::from_secs(10);

/// How often a link looks for a save that no one here made.
const LOOK_EVERY: Duration = Duration::from_millis(250);

/// The most that the board may take in an answer, and the tasks in the answer to a change. What does
/// not fit into a frame is never received: a board like that is lost to every device, and a change
/// would seem to have failed that is saved. There is room for what a save adds.
const ANSWER_MAX: usize = MAX_FRAME / 2;

/// The requests that are answered.
pub(super) const METHODS: [&str; 9] = [
    "ping",
    "board",
    "task",
    "projects",
    "presence",
    "watch",
    "check-base",
    "change",
    "replay",
];

/// One request, by its method, with its params.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case", deny_unknown_fields)]
pub(crate) enum Operation {
    /// Whether the other side is there.
    Ping {},
    /// The board, as far as the device sees it.
    Board {},
    /// One task of it.
    Task {
        task: TaskRef,
    },
    Projects {},
    /// Who is connected.
    Presence {},
    /// From now on tell this device when the board changes. Answers with where it is now.
    Watch {},
    /// Whether a base is a branch where a task would run.
    CheckBase(CheckBase),
    Change(Changes),
    /// A change that waited on the device.
    Replay(Replay),
}

impl Operation {
    fn read(method: &str, params: Value) -> Result<Self, RpcError> {
        if !METHODS.contains(&method) {
            return Err(RpcError::unknown_method(method));
        }
        let params = match params {
            Value::Null => json!({}),
            params => params,
        };
        serde_json::from_value(json!({ method: params }))
            .map_err(|error| RpcError::new("invalid-params", format!("{method}: {error}")))
    }
}

/// A base of a task in `project`, sent to `env` itself.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct CheckBase {
    pub(crate) project: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub(crate) env: Option<EnvId>,
    pub(crate) base: String,
}

/// Which state of which board, for whoever keeps a copy.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct BoardState {
    /// Names this state of the board. It says nothing about which of two is newer.
    pub(crate) version: String,
    /// Which history of the board it is part of.
    pub(crate) generation: Uuid,
}

/// What came of [`Changes`].
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct Changed {
    pub(crate) board: BoardState,
    /// What each change was made to, in their order.
    pub(crate) targets: Vec<Target>,
    /// Those of them that are tasks, each once, as they are now, and the ones a completion moved
    /// on when there is room for them.
    pub(crate) tasks: Vec<TaskView>,
    /// The tasks that a completion moved on.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub(crate) released: Vec<ReleasedView>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub(crate) note: Option<String>,
}

/// What came of a [`Replay`].
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub(crate) enum Replayed {
    /// It is on the board, since now or since it came before.
    Applied(Applied),
    /// Someone else changed the same meanwhile. Nothing was made of it.
    Conflict(Conflict),
    /// Another change has its number, or a later one. Nothing was made of it: with a number past
    /// this one it is taken.
    Behind(u64),
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct Applied {
    /// The numbers that its new tasks got.
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub(crate) numbers: BTreeMap<Uuid, u64>,
    /// The tasks that it changed, right after it. None when it came before.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub(crate) tasks: Vec<TaskBase>,
}

/// A device that proved itself, and the board that it proved itself to.
#[derive(Debug, Clone)]
pub(super) struct Caller {
    pub(super) device: Uuid,
    pub(super) home: Home,
}

/// What a link told its device of last, once it asked to be told.
#[derive(Default)]
pub(super) struct Watch(Mutex<Option<Told>>);

struct Told {
    /// The state of the board.
    version: String,
    /// The wake up to which the saves of this server are told.
    wake: u64,
}

impl Watch {
    fn start(&self, version: String, wake: u64) {
        let mut told = self.0.lock().unwrap_or_else(PoisonError::into_inner);
        *told = Some(Told { version, wake });
    }

    /// The states that the device was not told of, oldest first: each that this server saved, and
    /// then `now`, the one that the board was seen in after the wake `seen`. They are taken as
    /// told from now on.
    fn news(&self, live: &Live, now: String, seen: u64) -> Vec<String> {
        let mut told = self.0.lock().unwrap_or_else(PoisonError::into_inner);
        let Some(told) = &mut *told else {
            return Vec::new();
        };
        let (wake, mut news) = live.saved_since(told.wake);
        told.wake = wake;
        // Seen before it was noted here.
        if let Some(known) = news.iter().rposition(|version| *version == told.version) {
            news.drain(..=known);
        }
        // Whether a save since then came before or after `now` is not known. The next look tells.
        if wake == seen {
            news.push(now);
        }
        news.dedup();
        news.retain(|version| *version != told.version);
        if let Some(last) = news.last() {
            told.version.clone_from(last);
        }
        news
    }

    fn watches(&self) -> bool {
        let told = self.0.lock().unwrap_or_else(PoisonError::into_inner);
        told.is_some()
    }
}

/// Why nothing was saved.
enum Failure {
    Refused(RpcError),
    /// For whoever sits at Home. It may name a path there.
    Store(String),
}

impl From<RpcError> for Failure {
    fn from(error: RpcError) -> Self {
        Self::Refused(error)
    }
}

impl From<StoreError> for Failure {
    fn from(error: StoreError) -> Self {
        Self::Store(error.to_string())
    }
}

/// What Home's `config.toml` says that a change goes by.
struct Settings {
    owner: Option<String>,
    /// `None` when it does not read.
    profiles: Option<AgentProfiles>,
}

impl Board {
    /// Do what `caller` asks for, if their role goes that far. `watch` is their link's.
    pub(super) fn answer(
        &self,
        caller: &Caller,
        watch: &Watch,
        method: &str,
        params: Value,
    ) -> Result<Value, RpcError> {
        // Each time: a link lives on for a moment after its device was revoked.
        self.device(caller.device, &caller.home)?;
        self.is_still(&caller.home)?;
        match Operation::read(method, params)? {
            Operation::Ping {} => Ok(Value::Null),
            Operation::Board {} => self.numbered_view(caller).map(|view| json!(view)),
            Operation::Task { task } => {
                let (state, device) = self.look(caller)?;
                let viewer = Viewer::of(&device);
                let seen = viewer.sees(&state);
                let id = apply::find(&state, &seen, task)?;
                let task = state.get(id);
                let task = task.map(|task| TaskView::of(task, &viewer, &state, &seen));
                Ok(json!(task))
            }
            Operation::Projects {} => {
                let (state, device) = self.look(caller)?;
                Ok(json!(view::projects(&state, &Viewer::of(&device))))
            }
            Operation::Presence {} => {
                let devices = self.devices.all();
                let mut devices = devices.map_err(|error| self.unreadable(error))?;
                // After them, as in [`Self::look`].
                let device = self.device(caller.device, &caller.home)?;
                devices.retain(|known| known.revoked.is_none());
                // Who else works on the board is no business of a worker's.
                devices.retain(|known| device.role != Role::Worker || known.id == device.id);
                Ok(json!(PresentView {
                    complete: !self.alone && device.role != Role::Worker,
                    here: self.live.present(&devices),
                }))
            }
            Operation::Watch {} => {
                // Before the version: a save in between is told once more, never missed.
                let (wake, _) = self.live.saved_since(u64::MAX);
                let version = self.version();
                watch.start(version.clone(), wake);
                Ok(json!(BoardState {
                    version,
                    generation: caller.home.generation,
                }))
            }
            Operation::CheckBase(asked) => self.check_base(caller, asked).map(|word| json!(word)),
            Operation::Change(changes) => self.change(caller, &changes).map(|done| json!(done)),
            Operation::Replay(replay) => self.replay(caller, &replay).map(|done| json!(done)),
        }
    }

    /// What the machine of a task says of its base, when that is a runner which is connected here.
    /// It only looks at its branches. No git runs on this machine for whoever asks.
    fn check_base(&self, caller: &Caller, asked: CheckBase) -> Result<BaseWord, RpcError> {
        let (state, device) = self.look(caller)?;
        if device.role < Role::Editor {
            let why = format!("a {} device may not set a base", device.role.key());
            return Err(RpcError::new("role-refused", why));
        }
        if !is_valid_branch_ref(&asked.base) {
            return Ok(BaseWord::Unknown("that is no branch name".into()));
        }
        let scope = TaskScope::Project {
            path: asked.project,
        };
        let Ok(Some(at)) = BaseAt::of(&state, &scope, asked.env.as_ref()) else {
            return Ok(BaseWord::Nobody);
        };
        let router = home_router(self.store.path(), false);
        Ok(router.remote(&at.env).knows_base(&at.project, &asked.base))
    }

    /// The board as `caller` sees it, with its place among the copies that were made for them. No
    /// other one is read or numbered meanwhile.
    fn numbered_view(&self, caller: &Caller) -> Result<BoardView, RpcError> {
        let machine = self.device(caller.device, &caller.home)?.machine();
        let mut read = None;
        let numbered = number_copy(self.store.path(), &machine, |_| {
            read = Some(self.view(caller)?);
            Ok::<_, RpcError>(Some(()))
        });
        let revision = match numbered {
            Ok(Ok(numbered)) => numbered.map_or(0, |(revision, ())| revision),
            Ok(Err(refused)) => return Err(refused),
            // It can still be read, and only nobody can say how new it is.
            Err(error) => {
                self.log.warn(&error.to_string());
                0
            }
        };
        let view = read.map_or_else(|| self.view(caller), Ok)?;
        Ok(BoardView { revision, ..view })
    }

    fn view(&self, caller: &Caller) -> Result<BoardView, RpcError> {
        // Before the board: a save in between then counts as another state of it.
        let version = self.version();
        let settings = self.settings();
        let (state, device) = self.look(caller)?;
        let beside = Beside {
            version,
            revision: 0,
            generation: caller.home.generation,
            signs: signs(&device, None, &settings),
            owner: settings.owner,
            agents: settings.profiles.map_or_else(Vec::new, |profiles| {
                profiles.names().map(str::to_string).collect()
            }),
            device: &device,
        };
        Ok(view::board(&state, &Viewer::of(&device), beside))
    }

    /// Make `changes` as `caller`, all of them in one save or none.
    pub(super) fn change(&self, caller: &Caller, changes: &Changes) -> Result<Changed, RpcError> {
        let device = self.device(caller.device, &caller.home)?;
        may_make(device.role, changes)?;
        self.are_new(changes)?;
        let settings = self.settings();
        #[cfg(test)]
        self.reached(Point::Change);
        let mut targets = Vec::new();
        // As it was judged: the role may have changed since the first look.
        let mut viewer = Viewer::of(&device);
        let saved = self.save(caller, |board, device| {
            may_make(device.role, changes)?;
            viewer = Viewer::of(device);
            for (id, revision) in &changes.expect {
                let id = apply::find(board, &viewer.sees(board), TaskRef::Id(*id))?;
                if board.get(id).map(|task| task.revision) != Some(*revision) {
                    let why = "a task changed on the board meanwhile; look again";
                    return Err(RpcError::new("task-changed", why));
                }
            }
            let agent = changes.agent.as_deref();
            let made = self.make(board, device, agent, &changes.changes, &settings)?;
            targets = made.targets;
            Ok(made.changed.then_some((made.next, made.actor)))
        })?;
        if saved.released.is_some() {
            // As after any board's save. The tasks are saved, whatever becomes of this.
            let _ = record_dismissed_notices(&self.store, saved.state.tasks());
        }
        let seen = viewer.sees(&saved.state);
        let (released, note) = view::released(saved.released.as_deref().unwrap_or_default());
        let mut tasks = touched(&targets, &saved.state, &seen, &viewer);
        // It is saved: what no longer fits is left out, and never makes a failure of it.
        let moved_on = released.iter().filter_map(|released| {
            let task = saved.state.task_by_number(released.number)?;
            Some(Target::Task(task.id))
        });
        let with_them = [targets.clone(), moved_on.collect()].concat();
        let with_them = touched(&with_them, &saved.state, &seen, &viewer);
        if fits(&with_them).is_ok() {
            tasks = with_them;
        }
        Ok(Changed {
            board: BoardState {
                version: self.version_of(saved.signature),
                generation: caller.home.generation,
            },
            tasks,
            targets,
            released,
            note,
        })
    }

    /// Make `changes` on a copy of `board` as `device`, by the rules for whoever asks from another
    /// machine.
    fn make(
        &self,
        board: &DomainState,
        device: &Device,
        agent: Option<&str>,
        changes: &[Change],
        settings: &Settings,
    ) -> Result<MadeHere, RpcError> {
        let viewer = Viewer::of(device);
        let actor = signs(device, agent, settings);
        let maker = Maker {
            viewer: &viewer,
            device: &device.name,
            actor: &actor,
            version: self.version(),
            profiles: settings.profiles.as_ref(),
        };
        let mut next = board.clone();
        let owner = settings.owner.clone();
        let made = acting_as(&actor, || {
            with_owner_name(owner, || make_all(&maker, &mut next, changes))
        });
        let (targets, changed) = made?;
        if changed {
            judge::judge(board, &next, &viewer)?;
            fits(&touched(&targets, &next, &viewer.sees(&next), &viewer))?;
            stays_readable(board, &next, device)?;
            next.as_one_change_since(board);
        }
        Ok(MadeHere {
            next,
            actor,
            targets,
            changed,
        })
    }

    /// Make a change of `caller` that waited, once: the board counts it in the save that makes it,
    /// and knows it again by its id. What nobody could know as it was made is looked at now: the
    /// role that the device has today, and what others made of the same tasks since ([`merge`]).
    ///
    /// Only what is on the board is counted. One that is refused, or in conflict, may come again.
    pub(super) fn replay(&self, caller: &Caller, replay: &Replay) -> Result<Replayed, RpcError> {
        let Replay {
            operation_id,
            seq,
            home_id,
            board_generation,
            device_id,
            base,
            changes,
        } = replay;
        let device = self.device(caller.device, &caller.home)?;
        if *board_generation != caller.home.generation || *home_id != caller.home.id {
            let why = "this change was made on another board, or on this one before a restore";
            return Err(RpcError::new("board-generation-mismatch", why));
        }
        if *device_id != device.id {
            let why = "this change is one of another device";
            return Err(RpcError::new("other-device", why));
        }
        let operation = OperationId {
            env: device.machine(),
            link: device.id,
            seq: *seq,
            id: *operation_id,
        };
        // Before its role is looked at: what is on the board already was allowed then, and to refuse
        // it now would tell the device that it is not there.
        if let Admission::Applied(before) = self.load(caller)?.admission(&operation) {
            return Ok(Replayed::Applied(before.into()));
        }
        may_make(device.role, changes)?;
        is_bounded(base, changes)?;
        let in_trash = self.in_trash(changes)?;
        let settings = self.settings();
        #[cfg(test)]
        self.reached(Point::Change);
        let mut answer = None;
        let mut targets = Vec::new();
        let mut viewer = Viewer::of(&device);
        let saved = self.save(caller, |board, device| {
            let mut known = board.clone();
            match known.admission(&operation) {
                Admission::Applied(before) => {
                    answer = Some(Replayed::Applied(before.into()));
                    return Ok(None);
                }
                Admission::Behind(last) => {
                    answer = Some(Replayed::Behind(last));
                    return Ok(None);
                }
                Admission::OtherLink => {
                    apply::know_machine(&mut known, &operation.env, &device.name)?;
                    known.begin_link(&operation.env, operation.link);
                }
                Admission::New => {}
            }
            may_make(device.role, changes)?;
            viewer = Viewer::of(device);
            let seen = viewer.sees(board);
            let is_agent = |name: &str| {
                let mut agents = settings.profiles.iter().flat_map(AgentProfiles::names);
                agents.any(|agent| agent == name)
            };
            let shown = merge::Board {
                state: board,
                viewer: &viewer,
                seen: &seen,
                in_trash: &in_trash,
                is_agent: &is_agent,
            };
            let left = match merge(&shown, base, changes) {
                Ok(left) => left,
                Err(Stop::Refused(error)) => return Err(error),
                Err(Stop::Conflict(conflict)) => {
                    fits(&conflict)?;
                    answer = Some(Replayed::Conflict(conflict));
                    return Ok(None);
                }
            };
            let made = self.make(&known, device, changes.agent.as_deref(), &left, &settings);
            let made = match made {
                // It was right where it was made. Since then a task was done or deleted, or runs
                // after this one by now.
                Err(error) if ["invalid-after", "after-loop"].contains(&error.code.as_str()) => {
                    let conflict = shown.about_after(&left, &error.message);
                    if conflict.tasks.is_empty() {
                        return Err(error);
                    }
                    fits(&conflict)?;
                    answer = Some(Replayed::Conflict(conflict));
                    return Ok(None);
                }
                made => made?,
            };
            let mut next = made.next;
            let numbers = added(changes).into_iter();
            let numbers = numbers.filter_map(|id| Some((id, next.get(id)?.number?)));
            // Also when it left nothing to make: made anew later, it might.
            next.admit(&operation, numbers.collect());
            targets = made.targets;
            Ok(Some((next, made.actor)))
        })?;
        if let Some(answer) = answer {
            return Ok(answer);
        }
        // As after any board's save. The tasks are saved, whatever becomes of this.
        let _ = record_dismissed_notices(&self.store, saved.state.tasks());
        let seen = viewer.sees(&saved.state);
        let tasks = touched(&targets, &saved.state, &seen, &viewer);
        let mut applied = match saved.state.admission(&operation) {
            Admission::Applied(now) => Applied::from(now),
            _ => return Err(self.unreadable("a change was saved and not counted")),
        };
        applied.tasks = tasks.iter().map(TaskBase::of).collect();
        Ok(Replayed::Applied(applied))
    }

    /// Whether no task that `changes` adds has the id of one in the trash. Two with one id there
    /// would read as one, and the other would be lost.
    fn are_new(&self, changes: &Changes) -> Result<(), RpcError> {
        match self.in_trash(changes)?.is_empty() {
            true => Ok(()),
            false => Err(apply::id_taken()),
        }
    }

    /// The tasks among those that `changes` add that are in the trash. Never asked while the store
    /// is locked, which this waits for.
    fn in_trash(&self, changes: &Changes) -> Result<HashSet<Uuid>, RpcError> {
        let ids = added(changes);
        if ids.is_empty() {
            return Ok(HashSet::new());
        }
        let trash = self.store.load_trash();
        let trash = trash.map_err(|error| self.unreadable(error))?;
        let there = trash.iter().map(|line| line.task.id);
        Ok(there.filter(|id| ids.contains(id)).collect())
    }

    /// Have the board know the machine of a device that may work on it, so that tasks can be sent
    /// there.
    pub(super) fn enroll(&self, caller: &Caller) -> Result<(), RpcError> {
        let enrolled = self.save(caller, |board, device| {
            if device.role < Role::Worker {
                return Ok(None);
            }
            let mut next = board.clone();
            let is_new = apply::know_machine(&mut next, &device.machine(), &device.name)?;
            Ok(is_new.then(|| (next, device.name.clone())))
        });
        enrolled.map(drop)
    }

    /// Save what `make` makes of the board, as long as `caller` is a device of it. Both are read
    /// under the locks that a revoke and a restore wait for, so neither comes between that and the
    /// save. Always the registry first: nothing that holds the store may wait for it.
    ///
    /// Nothing is launched on this machine, now or later: a task that would need an agent here stays
    /// ready. One that the owner approved for a runner is launched there once all is saved.
    fn save(
        &self,
        caller: &Caller,
        make: impl FnOnce(&DomainState, &Device) -> Result<Option<(DomainState, String)>, RpcError>,
    ) -> Result<SavedElsewhere, RpcError> {
        let registry = self.devices.until(Instant::now() + REGISTRY_WAIT);
        let saved = registry.while_unchanged(|| {
            let saved = save_releasing_elsewhere(&self.store, |board| -> Result<_, Failure> {
                let device = self.device(caller.device, &caller.home)?;
                if board.board_generation() != Some(caller.home.generation) {
                    return Err(restored().into());
                }
                Ok(make(board, &device)?)
            })?;
            if saved.released.is_some() {
                // Before the next one can save, so that they are noted in their order.
                self.live.saved(self.version_of(saved.signature));
            }
            Ok(saved)
        });
        let saved = saved.map_err(|error| self.unreadable(error))?;
        let mut saved = saved.map_err(|failure| match failure {
            Failure::Refused(error) => error,
            Failure::Store(error) => self.unreadable(error),
        })?;
        let launching = self.launch_approved(&saved.state);
        if let Some(released) = saved.released.as_mut() {
            released.extend(launching);
            released.sort_by_key(|released| released.number);
        }
        Ok(saved)
    }

    /// The board, and `caller` as Home has them once it was read. In this order: one who was
    /// revoked or given another role before a save gets nothing of what that saved.
    fn look(&self, caller: &Caller) -> Result<(DomainState, Device), RpcError> {
        #[cfg(test)]
        self.reached(Point::Look);
        let state = self.load(caller)?;
        let device = self.device(caller.device, &caller.home)?;
        Ok((state, device))
    }

    /// The board that `caller` proved themselves to.
    fn load(&self, caller: &Caller) -> Result<DomainState, RpcError> {
        let state = self.store.load().map_err(|error| self.unreadable(error))?;
        match state.board_generation() == Some(caller.home.generation) {
            true => Ok(state),
            false => Err(restored()),
        }
    }

    fn settings(&self) -> Settings {
        let config = ConfigDocument::read(self.store.path());
        let profiles = config.agent_profiles();
        if let Err(error) = &profiles {
            self.log.warn(&error.to_string());
        }
        let profiles = profiles.ok();
        let nobody = AgentProfiles::default();
        Settings {
            owner: config.owner_name(profiles.as_ref().unwrap_or(&nobody)).name,
            profiles,
        }
    }

    fn version(&self) -> String {
        self.version_of(self.store.state_signature())
    }

    /// Names the store as `signature` has it with the settings beside it, and tells nothing else.
    fn version_of(&self, signature: Option<StoreSignature>) -> String {
        let settings = ConfigDocument::stamp(self.store.path());
        let mut digest = DefaultHasher::new();
        format!("{signature:?} {settings:?}").hash(&mut digest);
        format!("{:016x}", digest.finish())
    }

    /// Tell the device at the other end of `link` each time the board changes, until it ends.
    pub(super) fn tell(&self, link: &Connection, caller: &Caller, watch: &Watch) {
        let mut last = 0;
        while link.ended_within(Duration::ZERO).is_none() {
            last = self.live.wait_after(last, LOOK_EVERY);
            if !watch.watches() {
                continue;
            }
            let news = watch.news(&self.live, self.version(), last);
            if news.is_empty() || !self.may_stay(caller.device, &caller.home) {
                continue;
            }
            for version in news {
                let state = BoardState {
                    version,
                    generation: caller.home.generation,
                };
                // One that is gone finds out by itself.
                let _ = link.peer().notify(BOARD_CHANGED, json!(state));
            }
        }
    }
}

/// What was made of the board for a device, and not saved yet.
struct MadeHere {
    next: DomainState,
    actor: String,
    targets: Vec<Target>,
    /// Whether anything is different.
    changed: bool,
}

impl From<AppliedChange> for Applied {
    fn from(applied: AppliedChange) -> Self {
        Self {
            numbers: applied.numbers,
            tasks: Vec::new(),
        }
    }
}

/// Whether changes that waited, and were made on `base`, are of a size that people and agents need.
/// Asked before any lock is taken, so that nobody waits for what is too long. How many bytes they are
/// is bounded by their frame.
fn is_bounded(base: &[TaskBase], changes: &Changes) -> Result<(), RpcError> {
    let refused = |why: String| Err(RpcError::new("invalid-params", why));
    if let Some(what) = changes.changes.iter().find_map(Change::cannot_wait) {
        return refused(format!("{what} is only made while Home is there"));
    }
    let new = changes.changes.iter().filter_map(|change| match change {
        Change::Add(new) => new.id,
        _ => None,
    });
    if repeats(new) {
        return refused("a task is added once".into());
    }
    if base.len() > MAX_CHANGES {
        return refused(format!("{MAX_CHANGES} tasks can be changed at most"));
    }
    if repeats(base.iter().map(|task| task.id)) {
        return refused("a task is given once as it was".into());
    }
    if base.iter().map(TaskBase::items).sum::<usize>() > MAX_BASE_ITEMS {
        return refused(format!(
            "the lists of the tasks have {MAX_BASE_ITEMS} entries at most"
        ));
    }
    Ok(())
}

/// Whether Home would look at `changes`, made on `base`, when they are sent later. There is room for
/// what goes with them.
pub(in crate::cli) fn can_be_sent(base: &[TaskBase], changes: &Changes) -> bool {
    is_bounded(base, changes).is_ok() && size_of(base) + size_of(changes) <= ANSWER_MAX
}

/// Whether a device may make each of `changes`, as far as that shows without the board.
fn may_make(role: Role, changes: &Changes) -> Result<(), RpcError> {
    let count = changes.changes.len();
    if count == 0 || count > MAX_CHANGES {
        let why = format!("1 to {MAX_CHANGES} changes can be made at once");
        return Err(RpcError::new("invalid-params", why));
    }
    let undoes = |change: &Change| matches!(change, Change::Undo(_));
    if count > 1 && changes.changes.iter().any(undoes) {
        return Err(RpcError::new("invalid-params", "an undo goes alone"));
    }
    if changes.expect.len() > MAX_CHANGES {
        let why = format!("{MAX_CHANGES} tasks can be expected at most");
        return Err(RpcError::new("invalid-params", why));
    }
    changes.changes.iter().try_for_each(|change| {
        change.allowed(role)?;
        change.is_bounded()
    })?;
    if changes.changes.iter().map(Change::ticks).sum::<usize>() > MAX_ITEMS {
        let why = format!("{MAX_ITEMS} checks and steps can be ticked at once");
        return Err(RpcError::new("invalid-params", why));
    }
    Ok(())
}

/// What came of [`rehearse`].
pub(in crate::cli) struct Rehearsed {
    pub(in crate::cli) state: DomainState,
    /// The tasks that are different, as they are then.
    pub(in crate::cli) tasks: Vec<TaskView>,
    /// Those of them that a completion started, each with the one that was completed.
    pub(in crate::cli) started: Vec<(Uuid, Uuid)>,
    /// The tasks that the changes name, as they were before.
    pub(in crate::cli) base: Vec<TaskBase>,
}

/// Make `changes` on `board`, a copy of it on the device `you` while Home is out of reach. By the
/// rules of Home: what it would refuse is refused here, when it can still be said to whoever asks.
/// `signs` is who Home says they are.
pub(in crate::cli) fn rehearse(
    board: &DomainState,
    you: &DeviceView,
    signs: &str,
    agents: &[String],
    owner: Option<&str>,
    changes: &Changes,
) -> Result<Rehearsed, RpcError> {
    may_make(you.role, changes)?;
    let viewer = Viewer {
        role: you.role,
        machine: you.machine.clone(),
    };
    let actor = match (&changes.agent, you.role) {
        (None, _) => signs.to_string(),
        (Some(agent), Role::Owner) => agent.clone(),
        (Some(agent), _) => format!("{signs}/{agent}"),
    };
    let profiles = AgentProfiles::named(agents);
    let maker = Maker {
        viewer: &viewer,
        device: &you.name,
        actor: &actor,
        version: String::new(),
        profiles: Some(&profiles),
    };
    let mut next = board.clone();
    let owner = owner.map(str::to_string);
    let made = acting_as(&actor, || {
        with_owner_name(owner, || make_all(&maker, &mut next, &changes.changes))
    });
    let (mut targets, _) = made?;
    judge::judge(board, &next, &viewer)?;
    let started = acting_as(&actor, || release_on_a_copy(&mut next, &actor));
    targets.extend(started.iter().map(|(id, _)| Target::Task(*id)));
    next.as_one_change_since(board);
    let tasks = touched(&targets, &next, &viewer.sees(&next), &viewer);
    fits(&tasks)?;
    let seen = viewer.sees(board);
    let named = touches(changes, |of| apply::find(board, &seen, of).ok());
    let named: Vec<Target> = named.into_keys().map(Target::Task).collect();
    let base = touched(&named, board, &seen, &viewer);
    let base: Vec<TaskBase> = base.iter().map(TaskBase::of).collect();
    if !can_be_sent(&base, changes) {
        let why = "these changes are too long to be sent later; make fewer of them at once";
        return Err(RpcError::new("change-too-long", why));
    }
    Ok(Rehearsed {
        state: next,
        tasks,
        started,
        base,
    })
}

/// The tasks among `targets`, each once, as they are in `state`.
fn touched(targets: &[Target], state: &DomainState, seen: &Seen, viewer: &Viewer) -> Vec<TaskView> {
    let mut once = HashSet::new();
    let tasks = targets.iter().filter_map(|target| match target {
        Target::Task(id) if once.insert(*id) => state.get(*id).filter(|task| seen.has(task)),
        _ => None,
    });
    let views = tasks.map(|task| TaskView::of(task, viewer, state, seen));
    views.collect()
}

/// Whether `answer`, some tasks or what is in conflict about them, can be sent. Asked while nothing is saved yet.
fn fits(answer: &(impl Serialize + ?Sized)) -> Result<(), RpcError> {
    if size_of(answer) > ANSWER_MAX {
        let why = "these tasks are too long for one answer; change fewer of them at once";
        return Err(RpcError::new("answer-too-long", why));
    }
    Ok(())
}

/// Whether `next` can still be shown to every device: no one of them may take the board from the
/// others. One that is too long already may only get shorter.
fn stays_readable(
    board: &DomainState,
    next: &DomainState,
    device: &Device,
) -> Result<(), RpcError> {
    // The owner is shown the most. What is beside the tasks is short.
    let owner = Viewer {
        role: Role::Owner,
        ..Viewer::of(device)
    };
    let size = |state: &DomainState| {
        let beside = Beside {
            version: String::new(),
            revision: u64::MAX,
            generation: Uuid::nil(),
            signs: String::new(),
            owner: None,
            agents: Vec::new(),
            device,
        };
        size_of(&view::board(state, &owner, beside))
    };
    let now = size(next);
    if now > ANSWER_MAX && now >= size(board) {
        let why = "the board would be too long to be shown to a device; nothing was changed";
        return Err(RpcError::new("answer-too-long", why));
    }
    Ok(())
}

/// How many bytes `answer` takes on the way.
fn size_of(answer: &(impl Serialize + ?Sized)) -> usize {
    struct Counted(usize);
    impl io::Write for Counted {
        fn write(&mut self, bytes: &[u8]) -> io::Result<usize> {
            self.0 += bytes.len();
            Ok(bytes.len())
        }

        fn flush(&mut self) -> io::Result<()> {
            Ok(())
        }
    }
    let mut counted = Counted(0);
    // What cannot be written cannot be sent either.
    let written = serde_json::to_writer(&mut counted, answer);
    written.map_or(usize::MAX, |()| counted.0)
}

/// Make each of `changes` on `state`. Together they are one thing that the owner can undo. Those of
/// anyone else are none, or they would take the place of what the owner did last.
fn make_all(
    maker: &Maker<'_>,
    state: &mut DomainState,
    changes: &[Change],
) -> Result<(Vec<Target>, bool), RpcError> {
    let all = |state: &mut DomainState| {
        let mut targets = Vec::with_capacity(changes.len());
        let mut changed = false;
        for change in changes {
            let (target, is_new) = maker.make(state, change)?;
            targets.push(target);
            changed |= is_new;
        }
        Ok((targets, changed))
    };
    if maker.viewer.role == Role::Owner {
        return match changes {
            [Change::Undo(_)] => all(state),
            // One edit of several fields is several things to undo as well.
            _ => state.as_one_undo(all),
        };
    }
    let undoable = state.undo_len();
    let made = all(state);
    while state.undo_len() > undoable {
        state.pop_undo();
    }
    made
}

/// Who a change of `device` is recorded as made by. For the owner's own device that is the owner,
/// or the agent that says so, as on Home. For any other it begins with the device, which is all
/// that is known for sure, and is never a name of the owner's, whose words go to agents as theirs,
/// nor one of an agent's of Home.
fn signs(device: &Device, agent: Option<&str>, settings: &Settings) -> String {
    let owner = settings.owner.as_deref();
    let agent = agent.and_then(|name| normalize_thread(name).ok());
    let is_owner = |name: &str| {
        name.eq_ignore_ascii_case(OWNER)
            || name.eq_ignore_ascii_case("me")
            || owner.is_some_and(|owner| owner.eq_ignore_ascii_case(name))
    };
    if device.role == Role::Owner {
        return agent
            .filter(|name| !is_owner(name))
            .unwrap_or_else(|| OWNER.to_string());
    }
    let machine: EnvId = device.machine();
    let mut agents = settings.profiles.iter().flat_map(AgentProfiles::names);
    let is_agent = agents.any(|name| name == device.name);
    let name = match is_agent || is_owner(&device.name) {
        true => machine.as_str(),
        false => device.name.as_str(),
    };
    match agent {
        Some(agent) => format!("{name}/{agent}"),
        None => name.to_string(),
    }
}
