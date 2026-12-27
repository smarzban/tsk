//! One command on the board of Home. It works on a copy in memory. What it changed there goes to
//! Home before it says anything, so what it says is what was saved.

use std::cell::{Cell, Ref, RefCell};
use std::path::PathBuf;
use std::sync::{mpsc, Arc, Condvar, Mutex, PoisonError};
use std::time::{Duration, Instant};

use serde_json::{json, Value};

use super::place::{is_path, Known, Place};
use super::translate::{translate, Untranslated};
use super::{joined, Client, Failure, HomeBoard, HomeError, ANSWER};
use crate::cli::serve::rpc::change::{Change, Changes, NewCheckout};
use crate::cli::serve::rpc::view::ReleasedView;
use crate::cli::serve::rpc::{BoardState, BOARD_CHANGED};
use crate::context::snapshot_from_env;
use crate::device::Role;
use crate::devices::HomeCredentials;
use crate::domain::{DomainState, EnvId, TaskScope, OWNER};
use crate::scope::{remote_project_key, resolve_permissive_project_path, ProjectResolveError};
use crate::transport::{Handler, Peer, RpcError};

/// How long a watch waits before it looks for a Home that went away again.
const AGAIN: Duration = Duration::from_secs(2);

/// Why a command did not do what it was asked for.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) enum Setback {
    /// The board moved on under it. Run on the board as it is now, it may do.
    Overtaken,
    Failed(Failure),
}

/// Rings when Home says that the board changed, or the link ended.
#[derive(Clone, Default)]
struct Bell(Arc<(Mutex<u64>, Condvar)>);

impl Bell {
    fn rung(&self) -> u64 {
        *self.0 .0.lock().unwrap_or_else(PoisonError::into_inner)
    }

    /// Wait until it rang after `last`, up to `timeout`.
    fn wait_after(&self, last: u64, timeout: Duration) {
        let rung = self.0 .0.lock().unwrap_or_else(PoisonError::into_inner);
        let waited = self
            .0
             .1
            .wait_timeout_while(rung, timeout, |rung| *rung == last);
        drop(waited);
    }
}

impl Handler for Bell {
    fn request(&self, _: &Peer, method: &str, _: Value) -> Result<Value, RpcError> {
        // Nothing on this machine is Home's to ask for.
        Err(RpcError::unknown_method(method))
    }

    fn notification(&self, _: &Peer, method: &str, _: Value) {
        if method == BOARD_CHANGED {
            *self.0 .0.lock().unwrap_or_else(PoisonError::into_inner) += 1;
            self.0 .1.notify_all();
        }
    }
}

/// The board of Home, for one command.
pub(crate) struct HomeSession {
    state_dir: PathBuf,
    /// The Home it began with. This machine may join another one meanwhile.
    home: EnvId,
    bell: Bell,
    client: RefCell<Client>,
    board: RefCell<HomeBoard>,
    /// Where the command was given. `None` when nothing there can be a project.
    place: Option<Here>,
    setback: RefCell<Option<Setback>>,
    released: RefCell<Vec<ReleasedView>>,
    /// Whether this link is told when the board changes.
    watches: Cell<bool>,
}

struct Here {
    place: Place,
    in_git: bool,
}

impl HomeSession {
    pub(crate) fn open(credentials: &HomeCredentials, state_dir: PathBuf) -> Result<Self, Failure> {
        let bell = Bell::default();
        let client = Client::open(credentials, bell.clone())?;
        let board = client.board(ANSWER)?;
        Ok(Self {
            state_dir,
            home: credentials.home_id.clone(),
            bell,
            client: RefCell::new(client),
            board: RefCell::new(board),
            place: here(),
            setback: RefCell::default(),
            released: RefCell::default(),
            watches: Cell::new(false),
        })
    }

    pub(crate) fn board(&self) -> Ref<'_, HomeBoard> {
        self.board.borrow()
    }

    pub(crate) fn machine(&self) -> EnvId {
        self.board.borrow().machine().clone()
    }

    pub(crate) fn state(&self) -> DomainState {
        self.board.borrow().state.clone()
    }

    /// Get the board as it is now.
    pub(crate) fn refresh(&self) -> Result<(), Failure> {
        self.refresh_within(ANSWER)
    }

    fn refresh_within(&self, patience: Duration) -> Result<(), Failure> {
        let board = self.client.borrow().board(patience)?;
        self.board.replace(board);
        Ok(())
    }

    pub(crate) fn take_setback(&self) -> Option<Setback> {
        self.setback.borrow_mut().take()
    }

    /// The tasks that the last change moved on, as Home did it.
    pub(crate) fn take_released(&self) -> Vec<ReleasedView> {
        self.released.take()
    }

    /// Make `change` on the copy, and at Home what it changed there.
    pub(crate) fn transition<T>(
        &self,
        actor: &str,
        change: impl FnOnce(&mut DomainState) -> Result<(T, bool), String>,
    ) -> Result<T, String> {
        let before = self.state();
        let mut next = before.clone();
        let (result, changed) = change(&mut next)?;
        if changed {
            let made = translate(&before, &next.made_since(&before), actor, &self.machine());
            // The verb is about to say that it is done, so there has to be something to do.
            let sent = made.map_err(Setback::from).and_then(|made| {
                if made.changes.is_empty() {
                    return Err(Setback::Failed(Failure::Refused {
                        code: "home-only".into(),
                        message: "Home takes no such change from another machine".into(),
                    }));
                }
                self.send(&made)
            });
            sent.map_err(|setback| self.set_back(setback))?;
        }
        Ok(result)
    }

    /// End the command with `failure`.
    pub(crate) fn fail(&self, failure: Failure) -> String {
        self.set_back(Setback::Failed(failure))
    }

    /// Note why nothing is said of the change. The text is for a verb that says it all the same.
    fn set_back(&self, setback: Setback) -> String {
        let why = match &setback {
            Setback::Overtaken => "the board changed meanwhile".to_string(),
            Setback::Failed(failure) => failure.message().to_string(),
        };
        self.setback.replace(Some(setback));
        why
    }

    fn send(&self, changes: &Changes) -> Result<(), Setback> {
        let done = self.client.borrow().change(changes, ANSWER);
        let done = done.map_err(|failure| match failure {
            // A task may be gone by now, too. The verb says so itself on the board as it is.
            Failure::Refused { code, .. }
                if ["task-changed", "unknown-task", "id-taken", "title-changed"]
                    .contains(&code.as_str()) =>
            {
                Setback::Overtaken
            }
            failure => Setback::Failed(failure),
        })?;
        let next = self.board.borrow().with_tasks(done.tasks);
        self.board.replace(next);
        self.released.replace(done.released);
        Ok(())
    }

    /// Where the command was given.
    pub(crate) fn scope(&self, board: &DomainState) -> TaskScope {
        let Some(here) = &self.place else {
            return TaskScope::Global;
        };
        let known = here.place.known(board, &self.machine());
        match here.in_git || known != Known::No {
            true => here.place.scope(board, &self.machine()),
            false => TaskScope::Global,
        }
    }

    /// The project that `token` names: by its name on the board, or by a directory of this
    /// machine.
    pub(crate) fn project(
        &self,
        token: &str,
        board: &DomainState,
    ) -> Result<String, ProjectResolveError> {
        if !is_path(token) {
            return resolve_permissive_project_path(token, board, None);
        }
        let machine = self.machine();
        let place = Place::named(token);
        let scope = place.map(|place| place.scope(board, &machine));
        let gone = || board.project_at(&machine, token);
        match scope {
            Some(TaskScope::Project { path }) => Ok(path),
            _ => gone()
                .or_else(|| remote_project_key(&machine, token))
                .ok_or_else(|| ProjectResolveError::NoDirectory(token.to_string())),
        }
    }

    /// Have Home know the project that a new task goes to, when that is a directory of this
    /// machine: `token`, or where the command was given. Home finds it by where it is, then by
    /// what it is a clone of, and makes one of it last.
    pub(crate) fn settle(&self, token: Option<&str>) -> Result<(), String> {
        let place = match token {
            Some(token) if is_path(token) => Place::named(token),
            Some(_) => None,
            None => {
                let here = self.place.as_ref().filter(|here| here.in_git);
                here.map(|here| here.place.clone())
            }
        };
        let may = self.board.borrow().you.role >= Role::Editor;
        let Some(place) = place.filter(|_| may) else {
            return Ok(());
        };
        let known = place.known(&self.board.borrow().state, &self.machine());
        if matches!(known, Known::Here(_)) {
            return Ok(());
        }
        let title = Some(place.name().to_string());
        self.check_out(&place, None, title, false).map(drop)
    }

    /// Tell Home that `place` is a checkout of `project`. Without one Home finds it, or makes one
    /// that is called something like `title`: with `new` it only makes one, by that very name.
    /// Gives back the project's key.
    pub(crate) fn check_out(
        &self,
        place: &Place,
        project: Option<String>,
        title: Option<String>,
        new: bool,
    ) -> Result<String, String> {
        let made = Change::Checkout(NewCheckout {
            path: place.path.clone(),
            project,
            origin: place.origin.as_ref().map(ToString::to_string),
            title,
            new,
        });
        self.send(&Changes {
            agent: None,
            expect: Default::default(),
            changes: vec![made],
        })
        .and_then(|()| self.refresh().map_err(Setback::Failed))
        .map_err(|setback| self.set_back(setback))?;
        let known = place.known(&self.board.borrow().state, &self.machine());
        match known {
            Known::Here(project) => Ok(project),
            // It said that it was saved.
            _ => Err(format!("Home does not know {}", place.path)),
        }
    }

    /// Wait until the board is another one than the copy, up to `deadline`. False when it is not
    /// by then. An error is why nobody can tell, which may pass.
    pub(crate) fn wait_for_change(&self, deadline: Instant) -> Result<bool, Failure> {
        loop {
            let Some(left) = left_until(deadline) else {
                return Ok(false);
            };
            if !self.watches.get() {
                self.watch(deadline)?;
                continue;
            }
            let rung = self.bell.rung();
            let version = self.board.borrow().version.clone();
            let connection_ended = {
                let client = self.client.borrow();
                client.connection().ended_within(Duration::ZERO)
            };
            if let Some(why) = connection_ended {
                self.watches.set(false);
                return Err(Failure::Away(why));
            }
            // Asked for each time it rings: what it rang for may be in the copy already.
            self.refresh_within(left.min(ANSWER))
                .inspect_err(|_| self.watches.set(false))?;
            if self.board.borrow().version != version {
                return Ok(true);
            }
            // Woken now and then as well, to notice that the link ended.
            let left = deadline.saturating_duration_since(Instant::now());
            self.bell.wait_after(rung, left.min(ANSWER));
        }
    }

    /// Be told of changes from now on, over a new link when the last one ended.
    fn watch(&self, deadline: Instant) -> Result<(), Failure> {
        let ended = self
            .client
            .borrow()
            .connection()
            .ended_within(Duration::ZERO);
        let late = || Failure::Unanswered("Home did not answer in time".into());
        if ended.is_some() {
            std::thread::sleep(AGAIN.min(left_until(deadline).unwrap_or_default()));
            let credentials = joined(&self.state_dir)?
                .filter(|now| now.home_id == self.home)
                .ok_or_else(|| HomeError::refused("not-joined", "this machine left its Home"))?;
            let left = left_until(deadline).ok_or_else(late)?;
            let client = open_within(credentials, self.bell.clone(), left)?;
            self.client.replace(client);
        }
        let left = left_until(deadline).ok_or_else(late)?;
        let answer = self
            .client
            .borrow()
            .call("watch", json!({}), left.min(ANSWER))?;
        let _: BoardState =
            serde_json::from_value(answer).map_err(|_| super::copy::other_version())?;
        self.watches.set(true);
        Ok(())
    }
}

/// How long it is until `deadline`. `None` once it is there.
fn left_until(deadline: Instant) -> Option<Duration> {
    let left = deadline.saturating_duration_since(Instant::now());
    (!left.is_zero()).then_some(left)
}

/// Open a link, and give up on it after `patience`. Each way there has a patience of its own, and
/// there may be several.
fn open_within(
    credentials: HomeCredentials,
    bell: Bell,
    patience: Duration,
) -> Result<Client, Failure> {
    let (send, opened) = mpsc::channel();
    std::thread::spawn(move || send.send(Client::open(&credentials, bell)));
    match opened.recv_timeout(patience) {
        Ok(opened) => Ok(opened?),
        Err(_) => Err(Failure::Away("Home did not answer in time".into())),
    }
}

impl From<Untranslated> for Setback {
    fn from(why: Untranslated) -> Self {
        match why {
            Untranslated::Overtaken => Self::Overtaken,
            Untranslated::Unsayable(what) => Self::Failed(Failure::Refused {
                code: "home-only".into(),
                message: format!("{what} is changed only on the board's own machine"),
            }),
        }
    }
}

/// Where this process was started, as its environment and directory say.
fn here() -> Option<Here> {
    let directory = snapshot_from_env().this_repo?;
    if let Some(place) = Place::of_repository(&directory) {
        return Some(Here {
            place,
            in_git: true,
        });
    }
    let place = Place::named(&directory.to_string_lossy())?;
    Some(Here {
        place,
        in_git: false,
    })
}

/// Who a command says makes its changes. Home adds which device it is on.
pub(crate) fn agent(actor: &str) -> Option<String> {
    (actor != OWNER).then(|| actor.to_string())
}
