//! One command on the board of Home. It works on a copy in memory. What it changed there goes to
//! Home before it says anything, so what it says is what was saved. While Home is out of reach it
//! works on the board that is kept here, and what it changes is kept to be sent ([`Keeper`]).

use std::cell::{Cell, Ref, RefCell};
use std::path::PathBuf;
use std::sync::{mpsc, Arc, Condvar, Mutex, PoisonError};
use std::time::{Duration, Instant};

use serde_json::{json, Value};

use super::offline::{needs_home, Keeper, Kept};
use super::place::{absolute, is_path, Claim, Known, Launch, Place};
use super::route::{By, Others, Routed};
use super::translate::{translate, Untranslated};
use super::{joined, name_of, Client, Failure, HomeBoard, HomeError, ANSWER};
use crate::cli::serve::rpc::change::{Change, Changes, NewCheckout};
use crate::cli::serve::rpc::view::ReleasedView;
use crate::cli::serve::rpc::{BoardState, CheckBase, BOARD_CHANGED};
use crate::device::Role;
use crate::devices::HomeCredentials;
use crate::dispatch::exec::BaseWord;
use crate::domain::{DomainState, EnvId, TaskScope, OWNER};
use crate::homes::HomeName;
use crate::scope::{
    remote_project_key, resolve_permissive_project_path, resolve_project_path, ProjectResolveError,
};
use crate::transport::{Handler, Peer, RpcError};

/// How long a watch waits before it looks for a Home that went away again.
const AGAIN: Duration = Duration::from_secs(2);

/// How long a command that is done waits for the board with what it did, which it only keeps.
const KEEP: Duration = Duration::from_secs(10);

/// How often a wait looks whether the link is still there.
const LOOK: Duration = Duration::from_millis(200);

/// Why a command did not do what it was asked for.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) enum Setback {
    /// The board moved on under it. Run on the board as it is now, it may do.
    Overtaken,
    Failed(Failure),
}

/// How waiting for a change ended.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Waited {
    /// The board is another one, and the copy is that.
    Changed,
    /// The time is up, and Home had said until then that nothing changed.
    Quiet,
    /// The time was up before Home had said anything.
    CutShort,
}

/// Opens a link to Home.
pub(super) type OpenLink =
    Arc<dyn Fn(&HomeCredentials, Bell) -> Result<Client, Failure> + Send + Sync>;

/// Rings when Home says that the board changed.
#[derive(Clone, Default)]
pub(super) struct Bell(Arc<(Mutex<u64>, Condvar)>);

impl Bell {
    fn rung(&self) -> u64 {
        *self.0 .0.lock().unwrap_or_else(PoisonError::into_inner)
    }

    fn ring(&self) {
        *self.0 .0.lock().unwrap_or_else(PoisonError::into_inner) += 1;
        self.0 .1.notify_all();
    }

    /// Wait until it rang after `last`, up to `timeout`, and say whether it did.
    fn wait_after(&self, last: u64, timeout: Duration) -> bool {
        let rung = self.0 .0.lock().unwrap_or_else(PoisonError::into_inner);
        let waited = self
            .0
             .1
            .wait_timeout_while(rung, timeout, |rung| *rung == last);
        let (rung, _) = waited.unwrap_or_else(PoisonError::into_inner);
        *rung != last
    }
}

impl Handler for Bell {
    fn request(&self, _: &Peer, method: &str, _: Value) -> Result<Value, RpcError> {
        // Nothing on this machine is Home's to ask for.
        Err(RpcError::unknown_method(method))
    }

    fn notification(&self, _: &Peer, method: &str, _: Value) {
        if method == BOARD_CHANGED {
            self.ring();
        }
    }
}

/// The board of Home, for one command.
pub(crate) struct HomeSession {
    state_dir: PathBuf,
    /// The Home it began with. This machine may join another one meanwhile.
    home: EnvId,
    /// What people call it.
    name: String,
    keeper: Keeper,
    bell: Bell,
    /// `None` while Home is out of reach.
    client: RefCell<Option<Client>>,
    board: RefCell<HomeBoard>,
    /// What to say beside what the command says.
    notes: RefCell<Vec<String>>,
    /// The one of them that tells of the board that is kept here.
    away: RefCell<Option<String>>,
    /// What it is called on this machine, when it has a name.
    called: Option<HomeName>,
    /// Somebody said `--home` for this very command.
    is_flagged: bool,
    /// Where the command was given. `None` when nothing there can be a project, or when that is
    /// none of this Home's business.
    launch: Option<Launch>,
    /// Why it is not told of that.
    withheld: Option<String>,
    /// Whose directories it is never told of.
    others: Others,
    setback: RefCell<Option<Setback>>,
    released: RefCell<Vec<ReleasedView>>,
    /// Whether this link is told when the board changes.
    watches: Cell<bool>,
    dial: OpenLink,
    /// [`ANSWER`], but for tests.
    patience: Duration,
}

impl HomeSession {
    pub(crate) fn open(credentials: &HomeCredentials, state_dir: PathBuf) -> Result<Self, Failure> {
        Self::open_by(
            Arc::new(|credentials, bell| Ok(Client::open(credentials, bell)?)),
            credentials,
            state_dir,
        )
    }

    pub(super) fn open_by(
        dial: OpenLink,
        credentials: &HomeCredentials,
        state_dir: PathBuf,
    ) -> Result<Self, Failure> {
        let bell = Bell::default();
        let keeper = Keeper::new(&state_dir, credentials);
        let name = name_of(credentials);
        let mut notes = Vec::new();
        let mut away_note = None;
        let opened = dial(credentials, bell.clone()).and_then(|client| {
            keeper.entered();
            if let Some(why) = keeper.names_broken() {
                notes.push(format!("some names that tasks got here may be lost: {why}"));
            }
            // First: the board then has what was made here before.
            notes.extend(keeper.send_waiting(&client, ANSWER)?.told(&name));
            let (board, not_kept) = keeper.board(&client, ANSWER)?;
            if let Some(failure) = not_kept {
                let why = failure.message();
                notes.push(format!("no copy of the board is kept here: {why}"));
            }
            Ok((Some(client), board))
        });
        let (client, board) = match opened.map_err(|failure| keeper.heard(failure)) {
            Ok(opened) => opened,
            // Nothing was asked for yet, so it does not matter whether Home heard any of it.
            Err(away) if away.may_pass() => {
                let kept = keeper.kept(&away)?;
                let note = offline(&name, &kept);
                away_note = Some(note.clone());
                notes.push(note);
                (None, kept.board)
            }
            Err(refused) => return Err(refused),
        };
        Ok(Self {
            state_dir,
            home: credentials.home_id.clone(),
            name,
            keeper,
            bell,
            client: RefCell::new(client),
            board: RefCell::new(board),
            notes: RefCell::new(notes),
            away: RefCell::new(away_note),
            called: None,
            is_flagged: false,
            launch: None,
            withheld: None,
            others: Others::default(),
            setback: RefCell::default(),
            released: RefCell::default(),
            watches: Cell::new(false),
            dial,
            patience: ANSWER,
        })
    }

    /// For the one command that `routed` is for.
    pub(super) fn for_command(self, routed: Routed) -> Self {
        // The copy that was looked at may be older than what this Home has by now. Then it is told
        // nothing that it does not say itself: it has that very checkout, and no other one has.
        let doubted = routed.doubted.filter(|launch| {
            let board = self.board.borrow();
            let known = launch.place.known(&board.state, board.machine());
            known.claim() == Claim::Here && !routed.others.may_have(&launch.place)
        });
        let withheld = routed.withheld.filter(|_| doubted.is_none());
        Self {
            called: routed.home.name,
            is_flagged: routed.by == By::Flag,
            launch: routed.launch.or(doubted),
            withheld,
            others: routed.others,
            ..self
        }
    }

    /// For a command that every Home gets: this one is called `name` here.
    pub(super) fn called_as(self, name: Option<HomeName>) -> Self {
        Self {
            called: name,
            ..self
        }
    }

    /// What this Home is called on this machine, when it has a name.
    pub(crate) fn called(&self) -> Option<&HomeName> {
        self.called.as_ref()
    }

    /// What people call it here: that name, else the host it is on.
    pub(crate) fn title(&self) -> &str {
        self.called.as_ref().map_or(&self.name, HomeName::as_str)
    }

    /// The Home it began with.
    pub(crate) fn home_id(&self) -> &EnvId {
        &self.home
    }

    /// Where everything of this Home is on this machine.
    pub(crate) fn home_dir(&self) -> &std::path::Path {
        &self.state_dir
    }

    /// What Home can say of a base, which it asks the machine of the task about.
    pub(crate) fn knows_base(
        &self,
        scope: &TaskScope,
        env: Option<&EnvId>,
        base: &str,
    ) -> BaseWord {
        let (Some(client), TaskScope::Project { path }) = (&*self.client.borrow(), scope) else {
            return BaseWord::Nobody;
        };
        let asked = CheckBase {
            project: path.clone(),
            env: env.cloned(),
            base: base.to_string(),
        };
        let word = client.call("check-base", json!(asked), ANSWER).ok();
        word.and_then(|word| serde_json::from_value(word).ok())
            .unwrap_or(BaseWord::Nobody)
    }

    /// Whether the command works on the board that is kept here.
    pub(crate) fn is_offline(&self) -> bool {
        self.client.borrow().is_none()
    }

    /// What to say beside what the command says, a line each.
    pub(crate) fn take_notes(&self) -> Vec<String> {
        self.notes.take()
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
        let client = self.client.borrow();
        let board = match client.as_ref() {
            Some(client) => self.keeper.board(client, ANSWER)?.0,
            None => self.keeper.kept(&no_link())?.board,
        };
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
        if self.is_offline() {
            return self.transition_here(actor, change);
        }
        let before = self.state();
        let mut next = before.clone();
        let (result, changed) = change(&mut next)?;
        if changed {
            let made = translate(&before, &next.made_since(&before), actor, &self.machine());
            // The verb is about to say that it is done, so there has to be something to do.
            let sent = made.map_err(Setback::from).and_then(|made| {
                if made.changes.is_empty() {
                    return Err(Setback::Failed(home_only()));
                }
                self.send(&made)
            });
            sent.map_err(|setback| self.set_back(setback))?;
        }
        Ok(result)
    }

    /// [`Self::transition`] on the board that is kept here, for Home to hear of later.
    fn transition_here<T>(
        &self,
        actor: &str,
        change: impl FnOnce(&mut DomainState) -> Result<(T, bool), String>,
    ) -> Result<T, String> {
        /// Why nothing was kept.
        enum Not {
            /// The verb itself says so.
            Changed(String),
            Kept(Setback),
        }
        impl From<Failure> for Not {
            fn from(failure: Failure) -> Self {
                Self::Kept(Setback::Failed(failure))
            }
        }
        let queued = self.keeper.queue(|board| {
            let mut next = board.state.clone();
            let (result, changed) = change(&mut next).map_err(Not::Changed)?;
            if !changed {
                return Ok((result, None));
            }
            let made = next.made_since(&board.state);
            let made = translate(&board.state, &made, actor, board.machine());
            let made = made.map_err(|why| Not::Kept(why.into()))?;
            if made.changes.is_empty() {
                return Err(home_only().into());
            }
            Ok((
                result,
                Some((made, next.new_handles().into_iter().collect())),
            ))
        });
        let queued = queued.map_err(|not| match not {
            Not::Changed(why) => why,
            Not::Kept(setback) => self.set_back(setback),
        })?;
        self.released.replace(queued.released);
        // It takes the place of what was said of that as the board was opened, and of nothing else.
        let now = offline(&self.name, &queued.kept);
        let before = self.away.replace(Some(now.clone()));
        let mut notes = self.notes.borrow_mut();
        match notes
            .iter_mut()
            .find(|note| Some(&**note) == before.as_ref())
        {
            Some(note) => *note = now,
            None => notes.push(now),
        }
        drop(notes);
        self.board.replace(queued.kept.board);
        Ok(queued.made)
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
        let client = self.client.borrow();
        let client = client
            .as_ref()
            .ok_or_else(|| Setback::Failed(needs_home("this change")))?;
        let done = client.change(changes, ANSWER);
        let done = done.map_err(|failure| match failure {
            // A task may be gone by now, too. The verb says so itself on the board as it is.
            Failure::Refused { code, .. }
                if ["task-changed", "unknown-task", "id-taken", "title-changed"]
                    .contains(&code.as_str()) =>
            {
                Setback::Overtaken
            }
            failure => Setback::Failed(self.keeper.heard(failure)),
        })?;
        // With the whole board what was changed is also there once Home is out of reach.
        let next = match self.keeper.board(client, KEEP) {
            Ok((board, _)) => board,
            Err(_) => self.board.borrow().with_tasks(done.tasks),
        };
        self.board.replace(next);
        self.released.replace(done.released);
        Ok(())
    }

    /// Where the command was given.
    pub(crate) fn scope(&self, board: &DomainState) -> TaskScope {
        let machine = self.machine();
        let Some(launch) = &self.launch else {
            self.note_withheld();
            return TaskScope::Global;
        };
        if let Known::Several(projects) = launch.place.known(board, &machine) {
            let why = Known::ambiguous(&projects, board);
            self.note_once(format!("{} with -p", why.message()));
        }
        let project = launch.project(board, &machine);
        project.map_or(TaskScope::Global, |path| TaskScope::Project { path })
    }

    /// Say that the command goes by the desk, and why.
    fn note_withheld(&self) {
        if let Some(why) = &self.withheld {
            let home = self.title();
            self.note_once(format!(
                "{why}, so {home} is not told of it; this is the desk there"
            ));
        }
    }

    /// Say `note` beside what the command says. A scope is asked for more than once in a command.
    pub(crate) fn note_once(&self, note: String) {
        let mut notes = self.notes.borrow_mut();
        if !notes.contains(&note) {
            notes.push(note);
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
        let path = absolute(token);
        let gone = || board.project_at(&machine, &path);
        match scope {
            Some(TaskScope::Project { path }) => Ok(path),
            _ => gone()
                .or_else(|| remote_project_key(&machine, &path))
                .ok_or_else(|| ProjectResolveError::NoDirectory(token.to_string())),
        }
    }

    /// [`Self::project`], for a new task. Home hears nothing of one for a project that is not on its
    /// board.
    pub(crate) fn project_of_new(
        &self,
        token: &str,
        board: &DomainState,
    ) -> Result<String, ProjectResolveError> {
        match is_path(token) {
            true => self.project(token, board),
            false => resolve_project_path(token, board, None),
        }
    }

    /// Have Home know the projects that new tasks go to, where that is a directory of this machine:
    /// one that a token names, or for `None` where the command was given. Home finds it by where it
    /// is, then by what it is a clone of, and makes one of it last. It is told of none when one of
    /// them is not for it.
    pub(crate) fn settle<'a>(
        &self,
        tokens: impl IntoIterator<Item = Option<&'a str>>,
    ) -> Result<(), String> {
        let (board, machine) = (self.state(), self.machine());
        let is_known = |place: &Place| matches!(place.known(&board, &machine), Known::Here(_));
        let mut places = Vec::new();
        for token in tokens {
            let place = match token {
                Some(token) if is_path(token) => {
                    let named = Place::named(token);
                    let place = named.clone().unwrap_or_else(|| Place {
                        path: absolute(token),
                        origin: None,
                    });
                    self.may_tell(&place).map_err(|why| self.fail(why))?;
                    named
                }
                Some(_) => None,
                None => {
                    let launch = self.launch.as_ref().filter(|launch| launch.in_git);
                    launch.map(|launch| launch.place.clone())
                }
            };
            places.extend(place.filter(|place| !is_known(place)));
        }
        if self.board.borrow().you.role < Role::Editor {
            return Ok(());
        }
        for place in &places {
            if let Known::Several(projects) = place.known(&board, &machine) {
                return Err(self.fail(Known::ambiguous(&projects, &board)));
            }
        }
        for place in places {
            // Two of them may be the same one, which it knows by now.
            let known = place.known(&self.board.borrow().state, &machine);
            if matches!(known, Known::Here(_)) {
                continue;
            }
            if !self.is_offline() {
                let title = Some(place.name().to_string());
                self.tell(&place, None, title, false)?;
                continue;
            }
            // Home hears where a clone is the next time something is added there.
            if known == Known::No {
                return Err(self.fail(needs_home(&format!(
                    "the first task of {}, a directory Home does not know,",
                    place.path
                ))));
            }
        }
        Ok(())
    }

    /// Whether Home may hear of `place`: it has that checkout already, or no other Home of this
    /// machine has anything of it.
    fn may_tell(&self, place: &Place) -> Result<(), Failure> {
        let known = place.known(&self.board.borrow().state, &self.machine());
        self.others.check(place, known.claim())
    }

    /// [`Self::tell`], for a person who says what `place` is. One that another Home has goes only to
    /// a Home that they name with `--home`, and only by the path they give it (`is_said`).
    pub(crate) fn check_out(
        &self,
        place: &Place,
        is_said: bool,
        project: Option<String>,
        title: Option<String>,
        new: bool,
    ) -> Result<String, String> {
        if !(is_said && self.is_flagged) {
            self.may_tell(place).map_err(|why| self.fail(why))?;
        }
        self.tell(place, project, title, new)
    }

    /// Tell Home that `place` is a checkout of `project`. Without one Home finds it, or makes one
    /// that is called something like `title`: with `new` it only makes one, by that very name.
    /// Gives back the project's key.
    fn tell(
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

    /// Wait until the board is another one than the copy, up to `deadline`. An error is why nobody
    /// can tell, which may pass.
    pub(crate) fn wait_for_change(&self, deadline: Instant) -> Result<Waited, Failure> {
        let waited = self.wait_until(deadline);
        if waited.as_ref().is_err_and(Failure::may_pass) {
            // A Home that says nothing may be gone without a word. Only a new link tells.
            self.hang_up();
        }
        waited
    }

    fn wait_until(&self, deadline: Instant) -> Result<Waited, Failure> {
        if !self.watches.get() && !self.watch(deadline)? {
            return Ok(Waited::CutShort);
        }
        // How often it had rung when Home was last asked and said that nothing changed. While that
        // is all, nothing changed since.
        let mut unchanged_at = None;
        let up = |unchanged_at: Option<u64>| match unchanged_at == Some(self.bell.rung()) {
            true => Waited::Quiet,
            false => Waited::CutShort,
        };
        loop {
            let rung = self.bell.rung();
            // Asked for each time it rings: what it rang for may be in the copy already.
            let Some(board) = self.ask_for_board(deadline)? else {
                // The time was up before this answer was late. The one before may still hold.
                return Ok(up(unchanged_at));
            };
            let before = self.board.replace(board);
            if self.board.borrow().version != before.version {
                return Ok(Waited::Changed);
            }
            unchanged_at = Some(rung);
            // And now and then without: a link may go dead and look open.
            let ask_again = Instant::now() + self.patience;
            loop {
                if let Some(why) = self.ended() {
                    return Err(Failure::Away(why));
                }
                let Some(left) = left_until(deadline) else {
                    return Ok(up(unchanged_at));
                };
                // It does not ring for a link that ended.
                let rang = self.bell.wait_after(rung, left.min(LOOK));
                if rang || Instant::now() >= ask_again {
                    break;
                }
            }
        }
    }

    /// Be told of changes from now on, over a new link when the last one ended. False when that
    /// took until `deadline`.
    fn watch(&self, deadline: Instant) -> Result<bool, Failure> {
        if self.ended().is_some() {
            std::thread::sleep(AGAIN.min(left_until(deadline).unwrap_or_default()));
            let credentials = joined(&self.state_dir)?
                .filter(|now| now.home_id == self.home)
                .ok_or_else(|| HomeError::refused("not-joined", "this machine left its Home"))?;
            let Some(left) = left_until(deadline) else {
                return Ok(false);
            };
            let opened = open_within(Arc::clone(&self.dial), credentials, self.bell.clone(), left);
            let client = opened.map_err(|failure| self.keeper.heard(failure))?;
            self.keeper.entered();
            self.client.replace(Some(client));
        }
        let Some(answer) = self.ask("watch", deadline)? else {
            return Ok(false);
        };
        let _: BoardState =
            serde_json::from_value(answer).map_err(|_| super::copy::other_version())?;
        self.watches.set(true);
        Ok(true)
    }

    /// Ask Home, up to `deadline`. `None` when that came before the answer, and before an answer
    /// was late: that says nothing against Home.
    fn ask(&self, method: &str, deadline: Instant) -> Result<Option<Value>, Failure> {
        self.ask_by(deadline, |client, patience| {
            client.call_within(method, patience)
        })
    }

    fn ask_for_board(&self, deadline: Instant) -> Result<Option<HomeBoard>, Failure> {
        self.ask_by(deadline, |client, patience| {
            self.keeper.board_within(client, patience)
        })
    }

    fn ask_by<T>(
        &self,
        deadline: Instant,
        ask: impl FnOnce(&Client, Duration) -> Result<Option<T>, Failure>,
    ) -> Result<Option<T>, Failure> {
        let Some(left) = left_until(deadline) else {
            return Ok(None);
        };
        let client = self.client.borrow();
        let client = client.as_ref().ok_or_else(no_link)?;
        match ask(client, left.min(self.patience))? {
            None if left > self.patience => {
                Err(Failure::Unanswered("Home did not answer in time".into()))
            }
            answer => Ok(answer),
        }
    }

    /// Why the link ended, if it did.
    fn ended(&self) -> Option<String> {
        match self.client.borrow().as_ref() {
            Some(client) => client.connection().ended_within(Duration::ZERO),
            None => Some(no_link().message().to_string()),
        }
    }

    /// Give up on the link. The next wait opens another.
    fn hang_up(&self) {
        self.watches.set(false);
        let client = self.client.borrow();
        let Some(client) = client.as_ref() else {
            return;
        };
        let peer = client.connection().peer().clone();
        // It gives the other side a moment for what was sent, which a deadline may not have.
        std::thread::spawn(move || peer.close());
        client.connection().ended_within(AGAIN);
    }
}

/// What a command on the board that is `kept` here says beside its own words.
fn offline(name: &str, kept: &Kept) -> String {
    format!("Home {name} cannot be reached; this is {}", kept.told())
}

fn no_link() -> Failure {
    Failure::Away("Home cannot be reached".into())
}

fn home_only() -> Failure {
    Failure::Refused {
        code: "home-only".into(),
        message: "Home takes no such change from another machine".into(),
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
    dial: OpenLink,
    credentials: HomeCredentials,
    bell: Bell,
    patience: Duration,
) -> Result<Client, Failure> {
    let (send, opened) = mpsc::channel();
    std::thread::spawn(move || send.send(dial(&credentials, bell)));
    match opened.recv_timeout(patience) {
        Ok(opened) => opened,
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

/// Who a command says makes its changes. Home adds which device it is on.
pub(crate) fn agent(actor: &str) -> Option<String> {
    (actor != OWNER).then(|| actor.to_string())
}

#[cfg(test)]
mod tests {
    use super::super::testing::{temp_dir, TestHome};
    use super::*;
    use crate::domain::ProvenanceOrigin;
    use crate::store::TaskStore;

    const WAIT: Duration = Duration::from_secs(20);

    struct Watching {
        home: PathBuf,
        device: PathBuf,
        way: TestHome,
        session: HomeSession,
    }

    impl Drop for Watching {
        fn drop(&mut self) {
            for dir in [&self.home, &self.device] {
                let _ = std::fs::remove_dir_all(dir);
            }
        }
    }

    impl Watching {
        /// A session that has a copy of the board, and gives each question `patience`.
        fn new(patience: Duration) -> Self {
            let (home, device) = (temp_dir("home"), temp_dir("laptop"));
            let way = TestHome::open(&home);
            let own = way.join(&home, "laptop", Role::Editor, &device);
            let dial = {
                let way = way.clone();
                move |own: &HomeCredentials, bell: Bell| way.client(own, bell)
            };
            let session = HomeSession::open_by(Arc::new(dial), &own, device.clone());
            let mut session = session.unwrap_or_else(|failure| panic!("{failure:?}"));
            session.patience = patience;
            Self {
                home,
                device,
                way,
                session,
            }
        }

        fn change_the_board(&self) {
            let added = TaskStore::new(&self.home).locked_transition(|state| {
                let origin = ProvenanceOrigin::Manual;
                let made = state.create("news", None, TaskScope::Global, origin, None);
                made.map_err(|error| error.to_string())
            });
            added.expect("task");
        }

        fn wait(&self, up_to: Duration) -> Result<Waited, Failure> {
            self.session.wait_for_change(Instant::now() + up_to)
        }
    }

    /// The link still looks open, and nothing will ever come over it again.
    #[test]
    fn a_wait_leaves_a_link_that_went_dead_for_a_new_one() {
        let mut watching = Watching::new(WAIT);
        // However long the first answer takes here, there is one in the end.
        let asked = Instant::now();
        while watching.wait(Duration::from_millis(500)) != Ok(Waited::Quiet) {
            assert!(asked.elapsed() < WAIT, "Home never said anything");
        }
        watching.way.sleep_on_open_links();
        watching.change_the_board();
        // Only silence is waited for, which takes no luck.
        watching.session.patience = Duration::from_secs(1);
        let silent = watching.wait(WAIT);
        assert!(matches!(silent, Err(Failure::Unanswered(_))), "{silent:?}");
        watching.session.patience = WAIT;
        assert_eq!(watching.wait(WAIT), Ok(Waited::Changed));
        assert_eq!(watching.session.state().tasks().len(), 1);
        assert_eq!(watching.way.dialled(), 2);
    }

    /// A wait asks again now and then. When its time is up in the middle of that, what Home said
    /// before still holds, unless it said since that something changed.
    #[test]
    fn a_wait_whose_last_question_is_cut_short_was_quiet() {
        let mut watching = Watching::new(Duration::from_secs(3));
        watching.way.hold_boards_after(1);
        assert_eq!(watching.wait(Duration::from_secs(4)), Ok(Waited::Quiet));
        assert_eq!(watching.way.held_boards(), 1, "it was asked again");

        watching.session.patience = WAIT;
        let (way, bell) = (watching.way.clone(), watching.session.bell.clone());
        way.let_boards_go();
        way.hold_boards_after(1);
        let rings = std::thread::spawn(move || {
            while way.boards_to_pass() > 0 {
                std::thread::sleep(Duration::from_millis(5));
            }
            bell.ring();
        });
        assert_eq!(watching.wait(Duration::from_secs(2)), Ok(Waited::CutShort));
        rings.join().expect("rings");
    }

    /// Home says that something changed while the wait asks again, and its answer does not come in
    /// time: what it said before holds no more.
    #[test]
    fn a_change_during_the_last_question_of_a_wait_is_not_quiet() {
        let watching = Watching::new(Duration::from_secs(3));
        watching.way.hold_boards_after(1);
        let (way, bell) = (watching.way.clone(), watching.session.bell.clone());
        let until = Instant::now() + WAIT;
        let rings = std::thread::spawn(move || {
            while way.held_boards() == 0 && Instant::now() < until {
                std::thread::sleep(Duration::from_millis(5));
            }
            bell.ring();
            way.held_boards()
        });
        assert_eq!(watching.wait(Duration::from_secs(5)), Ok(Waited::CutShort));
        assert_eq!(rings.join().expect("rings"), 1, "while it was asked again");
    }

    /// Too little time for an answer says nothing against Home.
    #[test]
    fn a_wait_that_is_cut_short_is_no_failure() {
        let watching = Watching::new(WAIT);
        watching.way.sleep_on_open_links();
        let asked = Instant::now();
        let waited = watching.wait(Duration::from_millis(200));
        assert_eq!(waited, Ok(Waited::CutShort));
        assert_eq!(watching.wait(Duration::ZERO), Ok(Waited::CutShort));
        assert!(asked.elapsed() < WAIT / 2, "{:?}", asked.elapsed());
        assert_eq!(watching.way.dialled(), 1);
    }
}
