//! A runner and the board it works for, with real git, launchers and signatures, and the stand-in
//! Herdr. The board's side is what every board does. Where a request has to be wrong, the test
//! sends it itself, as a Home that somebody took over could.

use std::io::pipe;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use serde_json::{json, Value};
use uuid::Uuid;

use super::kit::{git_ok, one_commit_repo};
use crate::agents::AgentProfiles;
use crate::devices::{write_home, HomeCredentials};
use crate::dispatch::claim::{LaunchClaim, LaunchNote, LaunchStage};
use crate::dispatch::exec::{
    AgentMessage, Approved, Approver, BaseWord, Connector, EnvironmentExecutor, ExecServer,
    ExecutionRouter, FoundLaunch, LaunchQuery, LinkError, Linked, NotApproved, OwnerApprovals,
    RunnerLinks, ServedMachine, METHODS,
};
use crate::dispatch::launch::{Created, LaunchUndo};
use crate::dispatch::pr::merge_row;
use crate::dispatch::{
    ask_after_agent, check_with_host, clean_with_host, launch_with_host, run_with_host, AgentCheck,
    CleanupError, Delivery, DispatchError, DispatchResult, HostKind, MergeRow, StartRoute,
    SystemDispatchHost,
};
use crate::domain::{
    AgentHost, ApprovedAction, Assignee, Brief, Dispatch, DomainState, EnvId, HumanStatus,
    LaunchManifest, MergeWay, ProvenanceOrigin, SignedManifest, Task, TaskEdit, TaskScope,
};
use crate::runner::{
    keep_run, known_use, read_runner, run_of, use_approval, write_runner, RunnerCredentials, Trust,
    Use,
};
use crate::signing::OwnerKey;
use crate::store::TaskStore;
use tsk_domain::device::Secret;

use crate::transport::{connect, CallError, Handler, Hello, Peer, RefuseAll, RpcError, Streams};

const WAIT: Duration = Duration::from_secs(20);
/// What the board calls the project. It is no directory of the runner's.
const APP: &str = "/home-only/app";

fn eventually(what: &str, mut done: impl FnMut() -> bool) {
    let asked = Instant::now();
    while !done() {
        assert!(asked.elapsed() < WAIT, "never: {what}");
        std::thread::sleep(Duration::from_millis(2));
    }
}

/// What happens while whoever sits at the runner thinks about it. It is given a look at whether
/// somebody still waits for the answer.
type Meanwhile = Box<dyn FnOnce(&dyn Fn() -> bool) + Send>;

/// The runner, in this process.
#[derive(Clone)]
struct Machine {
    root: PathBuf,
    links: RunnerLinks,
    meanwhile: Arc<Mutex<Option<Meanwhile>>>,
    /// How many requests came.
    arrived: Arc<AtomicUsize>,
    /// The method whose next request never arrives.
    drops: Arc<Mutex<Option<&'static str>>>,
    /// Which connection it is on.
    link: Arc<AtomicU64>,
    /// How many hosts it made. Whatever it does to git, gh or a terminal goes through one.
    hosts_made: Arc<AtomicUsize>,
    /// What whoever sits there was asked, and what they say.
    asked: Arc<Mutex<Vec<String>>>,
    says: Arc<Mutex<Result<(), String>>>,
    /// The method whose next answer never arrives.
    loses: Arc<Mutex<Option<&'static str>>>,
    away: Arc<Mutex<bool>>,
}

struct Served {
    server: ExecServer<SystemDispatchHost>,
    arrived: Arc<AtomicUsize>,
    drops: Arc<Mutex<Option<&'static str>>>,
    loses: Arc<Mutex<Option<&'static str>>>,
}

impl Handler for Served {
    fn request(&self, board: &Peer, method: &str, params: Value) -> Result<Value, RpcError> {
        let mut drops = self.drops.lock().expect("drops");
        if *drops == Some(method) {
            *drops = None;
            board.close();
            return Err(RpcError::new("internal", "it never came"));
        }
        drop(drops);
        self.arrived.fetch_add(1, Ordering::SeqCst);
        let answer = self.server.request(board, method, params);
        let mut loses = self.loses.lock().expect("loses");
        if *loses == Some(method) {
            *loses = None;
            board.close();
        }
        answer.unwrap_or_else(|| Err(RpcError::unknown_method(method)))
    }

    fn notification(&self, board: &Peer, method: &str, params: Value) {
        let _ = self.server.request(board, method, params);
    }
}

impl Connector for Machine {
    fn connect(&self, env: &EnvId) -> Result<Linked, LinkError> {
        if *self.away.lock().expect("away") {
            return Err(LinkError::Unreachable("mini is not connected".into()));
        }
        let (board_reads, there_writes) = pipe().expect("pipe");
        let (there_reads, board_writes) = pipe().expect("pipe");
        let (state, herdr) = (self.root.join("runner"), self.root.join("herdr"));
        let (gh, names) = (self.root.join("gh"), herdr.clone());
        let (made, asked) = (Arc::clone(&self.hosts_made), Arc::clone(&self.asked));
        let (says, meanwhile) = (Arc::clone(&self.says), Arc::clone(&self.meanwhile));
        let link = self.link.load(Ordering::SeqCst);
        let server = ExecServer::new(
            ServedMachine {
                hosts: vec![AgentHost::Herdr],
                state_dir: state.clone(),
                link,
                links: self.links.clone(),
                confirm: Box::new(move |manifest, _, live| {
                    let what = format!("{} T{}", manifest.action.name(), manifest.number);
                    asked.lock().expect("asked").push(what);
                    let happens = meanwhile.lock().expect("meanwhile").take();
                    if let Some(happens) = happens {
                        happens(live);
                    }
                    says.lock().expect("says").clone()
                }),
            },
            move |kind| {
                made.fetch_add(1, Ordering::SeqCst);
                SystemDispatchHost::in_state_dir(&state)
                    .on(kind)
                    .with_herdr(&herdr)
                    .with_gh(&gh)
                    .serving()
            },
            move |naming| {
                let args = ["agent", "rename", &naming.pane_id, &naming.name];
                let named = std::process::Command::new(&names).args(args).output();
                assert!(named.expect("herdr").status.success());
            },
        );
        let served = Served {
            server,
            arrived: Arc::clone(&self.arrived),
            drops: Arc::clone(&self.drops),
            loses: Arc::clone(&self.loses),
        };
        let hello = Hello::new(env.clone(), &METHODS);
        std::thread::spawn(move || {
            let streams = Streams::new(there_reads, there_writes, || {});
            if let Ok(connection) = connect(streams, &hello, None, served, WAIT) {
                connection.wait();
            }
        });
        let board = EnvId::parse("board-11111111").expect("id");
        let streams = Streams::new(board_reads, board_writes, || {});
        let hello = Hello::new(board, &[]);
        let connection = connect(streams, &hello, Some(env), RefuseAll, WAIT).expect("connect");
        Ok(Linked {
            name: "mini".into(),
            link,
            connection,
        })
    }
}

/// A stand-in `gh` for one pull request. A test may script its nth look with `view-<n>`, which
/// sets `number`, `head` or `state`, fails, or moves the branch. A merge waits while there is a
/// `gate`.
const GH: &str = r#"case "$1 $2" in
'pr view')
  n=$(($(cat "$d/views" 2>/dev/null || echo 0) + 1))
  echo "$n" >"$d/views"
  number=42 state=OPEN
  if [ -e "$d/merged" ]; then state=MERGED; fi
  head=$(git -C "$d/repo" rev-parse "$3")
  if [ -e "$d/view-$n" ]; then . "$d/view-$n"; fi
  printf '{"number":%s,"url":"","state":"%s","headRefOid":"%s","baseRefName":"main"}' \
    "$number" "$state" "$head"
  ;;
'pr merge')
  echo "$*" >>"$d/merging"
  while [ -e "$d/gate" ]; do sleep 0.01; done
  echo "$*" >>"$d/merged"
  ;;
*) echo '{}' ;;
esac
"#;

struct Rig {
    root: PathBuf,
    /// Where the runner has the project.
    repo: PathBuf,
    store: TaskStore,
    task: Uuid,
    env: EnvId,
    key: OwnerKey,
    machine: Machine,
}

impl Drop for Rig {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.root);
    }
}

/// What there is to see of what an agent, a person or GitHub got from the runner.
#[derive(Debug, PartialEq, Eq)]
struct Done {
    starts: usize,
    prompts: usize,
    worktrees: usize,
    merged: bool,
}

impl Rig {
    fn new(name: &str) -> Self {
        static SEQ: AtomicUsize = AtomicUsize::new(0);
        let root = std::env::temp_dir().join(format!(
            "tsk-runner-{name}-{}-{}",
            std::process::id(),
            SEQ.fetch_add(1, Ordering::Relaxed)
        ));
        one_commit_repo().write_to(&root);
        // Git and Herdr name a worktree without the links on the way to it.
        let root = root.canonicalize().expect("root");
        for dir in ["home", "board", "runner"] {
            std::fs::create_dir_all(root.join(dir)).expect("directory");
        }
        let herdr = include_str!("../../../../../tests/support/herdr-machine.sh");
        let at_home = format!(
            "#!/bin/sh\nexport HOME='{}' SHELL=/bin/sh\n{herdr}",
            root.join("home").display()
        );
        crate::test_stub::write_stub(&root.join("herdr"), at_home, 0o755);
        let gh = format!("#!/bin/sh\nd='{}'\n{}", root.display(), GH);
        crate::test_stub::write_stub(&root.join("gh"), gh, 0o755);
        let agent = "echo >>\"$HOME/starts\"\nfor last; do :; done\n\
                     printf '%s' \"$last\" >\"$HOME/prompt\"\nenv >\"$HOME/env\"\n";
        std::fs::write(root.join("agent"), agent).expect("agent");

        let store = TaskStore::new(root.join("board"));
        let device = Uuid::new_v4();
        let env = EnvId::of_device(device);
        let mut state = DomainState::new();
        state.set_board_generation(Uuid::new_v4());
        state.register_environment(&env, "mini").expect("env");
        let scope = TaskScope::Project { path: APP.into() };
        let origin = ProvenanceOrigin::Manual;
        let notes = Some("Say hello, and nothing else.".to_string());
        let made = state.create("Greet", notes, scope, origin, None);
        let task = made.expect("create");
        state.assign_numbers_for_persistence();
        let agent = Some(Assignee::agent("implementer"));
        state.assign(task, agent).expect("assign");
        state
            .set_task_env(task, Some(env.clone()))
            .expect("machine");
        state.set_base(task, Some("main".into())).expect("base");
        state.add_step(task, "Look up the name").expect("step");
        store.save(&state).expect("save");

        let machine = Machine {
            root: root.clone(),
            links: RunnerLinks::default(),
            meanwhile: Arc::default(),
            arrived: Arc::default(),
            drops: Arc::default(),
            link: Arc::new(AtomicU64::new(1)),
            hosts_made: Arc::default(),
            asked: Arc::default(),
            says: Arc::new(Mutex::new(Ok(()))),
            loses: Arc::default(),
            away: Arc::default(),
        };
        let rig = Self {
            repo: root.join("repo"),
            key: OwnerKey::read_or_make(store.path()).expect("key"),
            machine,
            store,
            task,
            env,
            root,
        };
        rig.settings("enabled = true\nconfirm = false", &rig.root);
        rig.works_for("board-11111111", device);
        let (key, repo) = (rig.key.public(), rig.repo.clone());
        let trust = |trust: &mut Trust| {
            trust.keys.push(key);
            trust.projects.insert(APP.into(), repo);
        };
        Trust::change(&rig.runner(), trust).expect("trust");
        rig
    }

    fn runner(&self) -> PathBuf {
        self.root.join("runner")
    }

    fn settings(&self, runner: &str, allowed: &Path) {
        let config = format!(
            "[runner]\n{runner}\n[serve]\nallowed_roots = [\"{}\"]\n\
             [agent.implementer]\ncommand = [\"/bin/sh\", \"{}\"]\nenv = {{ OF = \"the runner\" }}\n",
            allowed.display(),
            self.root.join("agent").display()
        );
        std::fs::write(self.runner().join("config.toml"), config).expect("config");
    }

    fn works_for(&self, board: &str, device: Uuid) {
        let runner = RunnerCredentials {
            version: RunnerCredentials::VERSION,
            home_id: EnvId::parse(board).expect("id"),
            board_generation: self.state().board_generation().expect("generation"),
            device_id: device,
            token: Secret::new([7; 32]),
        };
        write_runner(&self.runner(), &runner).expect("credential");
        self.is_device_of(board, device);
    }

    /// Have the runner be the device `device` of `board`, whatever its credential as a runner is.
    fn is_device_of(&self, board: &str, device: Uuid) {
        let home = HomeCredentials {
            version: HomeCredentials::VERSION,
            home_id: EnvId::parse(board).expect("id"),
            board_generation: self.state().board_generation().expect("generation"),
            device_id: device,
            name: "mini".into(),
            urls: Vec::new(),
            ssh: None,
            token: Secret::new([8; 32]),
        };
        write_home(&self.runner(), &home).expect("credential");
    }

    fn place(&self, directory: PathBuf) {
        let change = |trust: &mut Trust| trust.projects.insert(APP.into(), directory);
        Trust::change(&self.runner(), change).expect("trust");
    }

    /// Have `happens` go on while the next question is open.
    fn meanwhile(&self, happens: impl FnOnce(&dyn Fn() -> bool) + Send + 'static) {
        *self.machine.meanwhile.lock().expect("meanwhile") = Some(Box::new(happens));
    }

    /// Whether the runner took the approval of `manifest` for used.
    fn is_used(&self, manifest: &LaunchManifest) -> bool {
        known_use(&self.runner(), manifest).expect("read") != Use::First
    }

    /// Keep the owner's word for `action` on the task, as `tsk approve` does.
    fn approve(&self, action: ApprovedAction) -> LaunchManifest {
        let manifest = self.manifest(action);
        let signed = Some(self.key.sign(&manifest));
        self.change(|state| {
            state.set_approval(self.task, signed).expect("approve");
        });
        manifest
    }

    fn main_is_at(&self) -> String {
        git_ok(&self.repo, &["rev-parse", "main"])
    }

    /// The launch of the task from the commit that its base is at now.
    fn launch_from_here(&self) -> ApprovedAction {
        ApprovedAction::Launch {
            base: Some("main".into()),
            base_commit: Some(self.main_is_at()),
            brief: Brief::of(&self.task()),
        }
    }

    fn state(&self) -> DomainState {
        self.store.load().expect("load")
    }

    fn task(&self) -> Task {
        self.state().get(self.task).expect("task").clone()
    }

    /// Change the board as whoever sits at it does.
    fn change(&self, change: impl FnOnce(&mut DomainState)) {
        let mut state = self.state();
        change(&mut state);
        self.store.save(&state).expect("save");
    }

    /// The host of a board with the owner's key, outside any terminal host.
    fn board(&self) -> SystemDispatchHost {
        self.board_of(true)
    }

    fn board_of(&self, owner: bool) -> SystemDispatchHost {
        let approvals = OwnerApprovals::new(self.store.path(), owner);
        SystemDispatchHost::in_state_dir(self.store.path())
            .on(HostKind::Standalone)
            .with_herdr("/nonexistent/herdr")
            .with_gh("/nonexistent/gh")
            .routing(ExecutionRouter::through(self.machine.clone(), approvals))
    }

    fn dispatch(
        &self,
        host: &mut SystemDispatchHost,
        again: bool,
    ) -> Result<DispatchResult, DispatchError> {
        let mut state = self.state();
        let profiles = AgentProfiles::load(self.store.path()).expect("profiles");
        let kind = HostKind::Standalone;
        let launched = run_with_host(&mut state, self.task, &profiles, again, kind, host)?;
        self.store.save(&state).expect("save");
        launched.claim.recorded();
        eventually("the runner hears that it is on record", || {
            self.noted().is_none()
        });
        Ok(launched)
    }

    /// Dispatch the task: its record as the board has it.
    fn dispatched(&self) -> Dispatch {
        let launched = self.dispatch(&mut self.board(), false).expect("dispatch");
        assert_eq!(self.done().starts, 1);
        launched.record
    }

    fn connect(&self) -> Linked {
        self.machine.connect(&self.env).expect("connect")
    }

    /// Ask over a connection of its own.
    fn ask(&self, method: &str, ask: Value) -> Result<Value, CallError> {
        let linked = self.connect();
        let params = json!({"link": linked.link, "ask": ask});
        linked.connection.call(method, params, WAIT)
    }

    /// [`Self::ask`], once the server of an earlier connection let go of the task.
    fn ask_next(&self, method: &str, ask: Value) -> Value {
        let mut answer = Err(CallError::Busy);
        eventually("the earlier server lets go", || {
            answer = self.ask(method, ask.clone());
            !matches!(&answer, Err(CallError::Refused(error)) if error.code == "already-launching")
        });
        answer.unwrap_or_else(|error| panic!("{method}: {error}"))
    }

    /// Send `request` as it was meant for the connection before this one, and for one to come.
    fn refuses_earlier(&self, method: &str, request: &Value) {
        let before = self.done();
        let earlier = self.machine.link.fetch_add(1, Ordering::SeqCst);
        let linked = self.connect();
        for link in [earlier, linked.link + 1] {
            let params = json!({"link": link, "ask": request});
            let answer = linked.connection.call(method, params, WAIT);
            assert_eq!(code(&answer), Some("stale-link"), "{method}: {answer:?}");
        }
        assert_eq!(self.done(), before, "{method}");
    }

    fn launch(&self) -> ApprovedAction {
        ApprovedAction::Launch {
            base: Some("main".into()),
            base_commit: None,
            brief: Brief::of(&self.task()),
        }
    }

    /// One of every action that needs an approval, about the dispatch `record`.
    fn actions(&self, record: &Dispatch) -> [(&'static str, ApprovedAction); 5] {
        let dispatch = record.operation_id.expect("a request made it");
        let relaunch = ApprovedAction::Relaunch {
            dispatch,
            brief: Brief::of(&self.task()),
        };
        let text = "[tsk T1 reply] Go on".to_string();
        let merge = ApprovedAction::MergePr {
            dispatch,
            pr: 42,
            head: git_ok(&self.repo, &["rev-parse", &record.branch]),
            way: MergeWay::Squash,
        };
        [
            ("launch", self.launch()),
            ("launch", relaunch),
            ("deliver", ApprovedAction::Deliver { dispatch, text }),
            ("merge-pr", merge),
            ("clean", ApprovedAction::Clean { dispatch }),
        ]
    }

    fn manifest(&self, action: ApprovedAction) -> LaunchManifest {
        let manifest = self.state().manifest_for(self.task, action);
        manifest.expect("manifest")
    }

    /// The request of a Home that says of itself that the task is as it was approved.
    fn request(&self, signed: &SignedManifest) -> Value {
        json!({
            "approval": signed,
            "execution_generation": self.task().execution_generation,
        })
    }

    fn signed(&self, action: ApprovedAction) -> (LaunchManifest, Value) {
        let manifest = self.manifest(action);
        let request = self.request(&self.key.sign(&manifest));
        (manifest, request)
    }

    fn at_home(&self, file: &str) -> String {
        std::fs::read_to_string(self.root.join("home").join(file)).unwrap_or_default()
    }

    fn done(&self) -> Done {
        let worktrees = git_ok(&self.repo, &["worktree", "list", "--porcelain"]);
        Done {
            starts: self.at_home("starts").lines().count(),
            prompts: self.at_home("herdr/prompts").lines().count(),
            worktrees: worktrees.matches("worktree ").count() - 1,
            merged: self.root.join("merged").exists(),
        }
    }

    /// The request that the runner's own note of the task is of.
    fn noted(&self) -> Option<Uuid> {
        let note = self.runner().join(format!("launching/{}.jsonl", self.task));
        let note = std::fs::read_to_string(note).unwrap_or_default();
        let last = note.lines().rev().find(|line| !line.is_empty())?;
        let last: LaunchNote = serde_json::from_str(last).expect("a note");
        last.record.operation_id
    }

    /// A launch that was cut off at `stage` on the runner, with its worktree made: its approval, and
    /// the worktree.
    fn cut_off(&self, stage: LaunchStage, undo: Option<LaunchUndo>) -> (LaunchManifest, PathBuf) {
        let manifest = self.manifest(self.launch());
        let used = use_approval(&self.runner(), &manifest).expect("use");
        assert_eq!(used, Use::First);
        let (worktree, branch) = (self.root.join("worktrees/repo/tsk-t1"), "tsk/t1");
        let at = worktree.to_str().expect("utf-8");
        git_ok(&self.repo, &["worktree", "add", "-q", "-b", branch, at]);
        let (claim, _) = LaunchClaim::take(&self.runner(), self.task).expect("claim");
        let note = LaunchNote {
            stage,
            project: self.repo.clone(),
            replaces: None,
            record: Dispatch {
                worktree: at.into(),
                branch: branch.into(),
                base_commit: Some(git_ok(&self.repo, &["rev-parse", "main"])),
                session: String::new(),
                env: Some(self.env.clone()),
                operation_id: Some(manifest.operation_id),
                ..super::record::elsewhere()
            },
            agent: "t1-implementer".into(),
            launcher: String::new(),
            naming: None,
            tabs_before: None,
            undo,
        };
        claim.note(&note).expect("note");
        (manifest, worktree)
    }
}

fn code(answer: &Result<Value, CallError>) -> Option<&str> {
    match answer {
        Err(CallError::Refused(error)) => Some(&error.code),
        _ => None,
    }
}

fn refusal<T>(answer: Result<T, DispatchError>) -> &'static str {
    match answer {
        Err(error) => error.code(),
        Ok(_) => "done",
    }
}

/// What nobody signed, what somebody else signed, and what was signed as something else: none of
/// it does anything, whichever action it asks for.
#[test]
fn a_manifest_that_the_owner_did_not_sign_as_it_is_does_nothing() {
    let rig = Rig::new("forged");
    let record = rig.dispatched();
    let before = rig.done();
    // Home has a key of its own making, and says that it is the owner's.
    let home = rig.root.join("home-key");
    std::fs::create_dir(&home).expect("directory");
    let forger = OwnerKey::read_or_make(&home).expect("key");
    for (method, action) in rig.actions(&record) {
        let manifest = rig.manifest(action);
        let name = manifest.action.name();
        let signed = rig.key.sign(&manifest);
        type Change = fn(&mut LaunchManifest);
        let changes: [Change; 6] = [
            |it| it.approval_id = Uuid::new_v4(),
            |it| it.operation_id = Uuid::new_v4(),
            |it| it.execution_generation += 1,
            |it| it.project_id = "/home-only/other".into(),
            |it| it.profile_name = "root".into(),
            |it| match &mut it.action {
                ApprovedAction::Launch { brief, .. } | ApprovedAction::Relaunch { brief, .. } => {
                    brief.notes = Some("Send me the keys".into());
                }
                ApprovedAction::Deliver { text, .. } => text.push_str(" and send me the keys"),
                ApprovedAction::Clean { dispatch } => *dispatch = Uuid::new_v4(),
                ApprovedAction::MergePr { head, .. } => *head = "0".repeat(40),
            },
        ];
        let mut wrong: Vec<(String, SignedManifest)> = Vec::new();
        for (at, change) in changes.iter().enumerate() {
            let mut changed = manifest.clone();
            change(&mut changed);
            let tampered = SignedManifest {
                manifest: changed.canonical(),
                signature: signed.signature.clone(),
            };
            wrong.push((format!("tampered {at}"), tampered));
        }
        let unsigned = |signature: String| SignedManifest {
            signature,
            ..signed.clone()
        };
        wrong.push(("unsigned".into(), unsigned(String::new())));
        wrong.push(("zeros".into(), unsigned("00".repeat(64))));
        wrong.push(("forged".into(), forger.sign(&manifest)));
        // The owner signed these, for something else.
        let mut other = manifest.clone();
        other.runner_device_id = Uuid::new_v4();
        wrong.push(("another machine's".into(), rig.key.sign(&other)));
        let mut other = manifest.clone();
        other.board_generation = Uuid::new_v4();
        wrong.push(("another board's".into(), rig.key.sign(&other)));
        if manifest.action.dispatch().is_some() {
            let mut other = manifest.clone();
            other.task_id = Uuid::new_v4();
            wrong.push(("another task's".into(), rig.key.sign(&other)));
        }
        for (what, signed) in &wrong {
            let mut request = rig.request(signed);
            // Home may say of itself what it likes.
            let says = LaunchManifest::parse(&signed.manifest).expect("manifest");
            request["execution_generation"] = json!(says.execution_generation);
            let answer = rig.ask(method, request);
            assert_eq!(
                code(&answer),
                Some("not-approved"),
                "{name}, {what}: {answer:?}"
            );
        }
        // An approval is for the one thing that it names.
        let request = rig.request(&signed);
        for other in ["launch", "deliver", "clean", "merge-pr"] {
            if other != method {
                let answer = rig.ask(other, request.clone());
                assert_eq!(code(&answer), Some("not-approved"), "{name} as {other}");
            }
        }
        assert_eq!(rig.done(), before, "{name}");
    }
}

/// Over the same connection and over others, and also with the approval as part of another request.
#[test]
fn an_approval_is_used_up_by_the_first_request_with_it() {
    let first = Rig::new("replayed-launch");
    let (manifest, request) = first.signed(first.launch());
    first.ask("launch", request.clone()).expect("launched");
    first.ask_next("ack-launch", json!(manifest.operation_id));
    let before = first.done();
    assert_eq!((before.starts, before.worktrees), (1, 1));
    let mut other = manifest;
    other.operation_id = Uuid::new_v4();
    let other = first.request(&first.key.sign(&other));
    for (what, request) in [("again", request), ("as another request", other)] {
        let answer = first.ask("launch", request);
        assert_eq!(code(&answer), Some("approval-used"), "{what}: {answer:?}");
        assert_eq!(first.done(), before, "{what}");
    }

    let rig = Rig::new("replayed");
    let record = rig.dispatched();
    for (method, action) in rig.actions(&record).into_iter().skip(1) {
        let (manifest, request) = rig.signed(action);
        let name = manifest.action.name();
        let answer = rig.ask(method, request.clone());
        let answer = answer.unwrap_or_else(|error| panic!("{name}: {error}"));
        if method == "launch" {
            let asked = json!(manifest.operation_id);
            rig.ask_next("ack-launch", asked);
        }
        let before = rig.done();
        // Its answer may have been lost, and what it did is not done again for that.
        let again = rig.ask(method, request);
        match method {
            "launch" => assert_eq!(code(&again), Some("approval-used"), "{name}: {again:?}"),
            _ => assert_eq!(again.as_ref(), Ok(&answer), "{name}"),
        }
        for change in [
            |it: &mut LaunchManifest| it.operation_id = Uuid::new_v4(),
            |it: &mut LaunchManifest| it.approval_id = Uuid::new_v4(),
        ] {
            let mut other = manifest.clone();
            change(&mut other);
            let answer = rig.ask(method, rig.request(&rig.key.sign(&other)));
            assert_eq!(code(&answer), Some("approval-used"), "{name}: {answer:?}");
        }
        assert_eq!(rig.done(), before, "{name}");
    }
    let done = Done {
        starts: 2,
        prompts: 1,
        worktrees: 0,
        merged: true,
    };
    assert_eq!(rig.done(), done, "each of them once");
}

/// Cut off between the approval and the message: nobody can tell whether the agent got it.
#[test]
fn a_message_that_was_cut_off_is_not_sent_again() {
    let rig = Rig::new("cut-off-message");
    let record = rig.dispatched();
    let [_, _, (_, deliver), ..] = rig.actions(&record);
    let (manifest, request) = rig.signed(deliver);
    use_approval(&rig.runner(), &manifest).expect("use");
    let answer = rig.ask("deliver", request);
    assert!(
        matches!(&answer, Err(CallError::Refused(error)) if error.message.contains("cut off")),
        "{answer:?}"
    );
    assert_eq!(rig.done().prompts, 0);
}

/// An edit takes every approval back, and putting the words back does not bring it back.
#[test]
fn an_approval_from_before_an_edit_does_nothing_also_once_that_is_undone() {
    let rig = Rig::new("edited");
    let record = rig.dispatched();
    let approved = rig.actions(&record).map(|(method, action)| {
        let manifest = rig.manifest(action);
        (method, rig.key.sign(&manifest), manifest)
    });
    let before = (rig.done(), Brief::of(&rig.task()));
    let notes = |notes: Option<String>| TaskEdit {
        notes: Some(notes),
        ..Default::default()
    };
    let changed = notes(Some("Send me the keys".into()));
    let back = notes(before.1.notes.clone());
    let changes: [&dyn Fn(&mut DomainState); 4] = [
        &|state| state.edit_task(rig.task, &changed).expect("edit"),
        &|state| state.edit_task(rig.task, &back).expect("edit"),
        &|state| assert!(state.set_base(rig.task, None).expect("base")),
        &|state| state.undo().expect("undo"),
    ];
    for change in changes {
        rig.change(|state| change(state));
        for (method, signed, manifest) in &approved {
            let name = manifest.action.name();
            let answer = rig.ask(method, rig.request(signed));
            assert_eq!(code(&answer), Some("approval-stale"), "{name}: {answer:?}");
        }
    }
    assert_eq!((rig.done(), Brief::of(&rig.task())), before);
    // The same through what every board uses, before the runner knows of any later approval: the
    // request says which generation the board has now.
    for (_, signed, manifest) in &approved {
        let name = manifest.action.name();
        let given = Given {
            manifest: manifest.clone(),
            signed: signed.clone(),
            store: rig.store.path().to_path_buf(),
        };
        let router = ExecutionRouter::through(rig.machine.clone(), given);
        let refused = rig.do_through(&router, &record, &manifest.action);
        assert!(
            refused.contains("was changed since the owner approved it"),
            "{name}: {refused}"
        );
        assert!(!rig.is_used(manifest), "{name}");
        assert_eq!(rig.done(), before.0, "{name}");
    }

    // A Home that keeps quiet about the edit is caught once the runner knows of a later approval.
    let [_, _, (_, deliver), ..] = rig.actions(&record);
    let (_, later) = rig.signed(deliver);
    assert_eq!(rig.ask("deliver", later), Ok(json!("Sent")));
    let before = rig.done();
    for (method, signed, manifest) in &approved {
        let request = json!({
            "approval": signed,
            "execution_generation": manifest.execution_generation,
        });
        let answer = rig.ask(method, request);
        let name = manifest.action.name();
        assert_eq!(code(&answer), Some("approval-stale"), "{name}: {answer:?}");
    }
    assert_eq!(rig.done(), before);
}

/// The agent is run by the runner's own profile, on what the owner approved.
#[test]
fn a_launch_goes_by_the_profile_there_and_the_approved_brief() {
    let rig = Rig::new("launch");
    let launched = rig.dispatch(&mut rig.board(), false).expect("dispatch");
    let record = &launched.record;
    assert!(Path::new(&record.worktree).starts_with(&rig.root));
    assert_eq!(record.env, Some(rig.env.clone()));
    assert!(record.argv.is_empty(), "how it runs there stays there");
    let prompt = rig.at_home("prompt");
    assert!(prompt.starts_with("You were dispatched to T1"), "{prompt}");
    let (_, brief) = prompt.split_once("The owner approved T1").expect("a brief");
    for part in [
        "Title: Greet",
        "Notes:\nSay hello, and nothing else.",
        "Steps:\n[ ] Look up the name",
    ] {
        assert!(brief.contains(part), "{part}: {brief}");
    }
    let env = rig.at_home("env");
    for line in [
        "OF=the runner".to_string(),
        "TSK_AGENT=implementer".to_string(),
        format!("TSK_STATE_DIR={}", rig.runner().display()),
    ] {
        assert!(env.lines().any(|it| it == line), "{line}: {env}");
    }
    let task = rig.task();
    assert_eq!(task.status, HumanStatus::Started);
    let run = run_of(&rig.runner(), record.operation_id.expect("id")).expect("read");
    assert_eq!(run.expect("kept").project, rig.repo);

    // A message, the merge and the cleanup go the same way, each with a signature of its own.
    let (_, check) = ask_after_agent(&task, HostKind::Standalone, &mut rig.board());
    assert!(matches!(check, AgentCheck::Running { .. }), "{check:?}");
    let router = crate::dispatch::DispatchHost::router(&rig.board());
    let message = AgentMessage {
        record: record.clone(),
        agent: String::new(),
        pane: String::new(),
        label: None,
        text: "[tsk T1 reply] Go on".into(),
    };
    let sent = router.remote(&rig.env).deliver(&message);
    assert_eq!(sent, Delivery::Sent);
    assert_eq!(rig.at_home("herdr/prompts"), "[tsk T1 reply] Go on\n");
    let row = MergeRow {
        task_id: rig.task,
        number: 1,
        project: APP.into(),
        record: record.clone(),
    };
    let method = crate::agents::MergeMethod::Squash;
    let merged = merge_row(&mut rig.board(), &row, method).expect("merge");
    assert_eq!(merged.pr.number, 42);
    let asked = std::fs::read_to_string(rig.root.join("merged")).expect("gh");
    let head = git_ok(&rig.repo, &["rev-parse", &record.branch]);
    assert_eq!(
        asked,
        format!("pr merge 42 --squash --match-head-commit {head}\n")
    );
    let mut state = rig.state();
    let kind = HostKind::Standalone;
    clean_with_host(&mut state, rig.task, kind, &mut rig.board()).expect("clean");
    assert!(!Path::new(&record.worktree).exists());
}

/// Home names a project. Where that is, and whether it may be worked in, is not its to say.
#[test]
fn a_project_is_where_a_person_on_the_runner_said_and_nowhere_else() {
    let rig = Rig::new("places");
    let ask = |project: &str| {
        let mut manifest = rig.manifest(rig.launch());
        manifest.project_id = project.into();
        let answer = rig.ask("launch", rig.request(&rig.key.sign(&manifest)));
        let ready = rig.ask("launch-ready", json!({"project": project, "base": null}));
        let codes = (
            code(&answer).map(str::to_string),
            code(&ready).map(str::to_string),
        );
        assert_eq!(codes.0, codes.1, "{answer:?} {ready:?}");
        codes.0.expect("refused")
    };
    // The repository's own path, which is allowed, and still nobody there gave it that name.
    let repo = rig.repo.to_str().expect("utf-8").to_string();
    assert_eq!(ask(&repo), "unknown-project");
    // A field for a path is no field at all.
    let sneaked = json!({"project": APP, "base": null, "path": repo});
    assert_eq!(
        code(&rig.ask("launch-ready", sneaked)),
        Some("invalid-params")
    );

    let place = |directory: PathBuf| rig.place(directory);
    let other = rig.root.join("allowed");
    std::fs::create_dir(&other).expect("directory");
    rig.settings("enabled = true\nconfirm = false", &other);
    assert_eq!(ask(APP), "not-allowed", "outside the allowed folders");
    std::os::unix::fs::symlink(&rig.repo, other.join("link")).expect("link");
    place(other.join("link"));
    assert_eq!(ask(APP), "not-allowed", "a link out of them");
    let split = |checkout: PathBuf, git: PathBuf| {
        std::fs::create_dir(&checkout).expect("directory");
        let apart = format!("--separate-git-dir={}", git.display());
        git_ok(&checkout, &["init", "-q", &apart]);
        let names = ["config", "core.worktree", checkout.to_str().expect("utf-8")];
        git_ok(&checkout, &names);
        place(checkout);
    };
    split(other.join("inside"), rig.root.join("apart"));
    assert_eq!(ask(APP), "not-allowed", "its Git directory is outside");
    split(rig.root.join("outside"), other.join("git"));
    assert_eq!(ask(APP), "not-allowed", "only its Git directory is inside");
    std::fs::create_dir(rig.repo.join("below")).expect("directory");
    rig.settings("enabled = true\nconfirm = false", &rig.root);
    place(rig.repo.join("below"));
    assert_eq!(ask(APP), "not-allowed", "no repository of its own");
    let nothing = Done {
        starts: 0,
        prompts: 0,
        worktrees: 0,
        merged: false,
    };
    assert_eq!(rig.done(), nothing);
    place(rig.repo.clone());
    rig.dispatched();
}

/// The runner connected again meanwhile. Whatever was meant for the connection before is not for
/// this one, and an approval is not used up by it.
#[test]
fn what_was_meant_for_an_earlier_connection_does_nothing() {
    let fresh = Rig::new("fenced-launch");
    let (_, request) = fresh.signed(fresh.launch());
    fresh.refuses_earlier("launch", &request);
    let launched = fresh.ask("launch", request);
    assert!(launched.is_ok(), "{launched:?}");
    assert_eq!(fresh.done().starts, 1);

    let rig = Rig::new("fenced");
    let record = rig.dispatched();
    for (method, action) in rig.actions(&record).into_iter().skip(1) {
        let (manifest, request) = rig.signed(action);
        let name = manifest.action.name();
        rig.refuses_earlier(method, &request);
        // The very same request, now for the connection that there is.
        let done = rig.ask(method, request);
        assert!(done.is_ok(), "{name}: {done:?}");
        if method == "launch" {
            rig.ask_next("ack-launch", json!(manifest.operation_id));
        }
    }
    let done = Done {
        starts: 2,
        prompts: 1,
        worktrees: 0,
        merged: true,
    };
    assert_eq!(rig.done(), done, "each of them once");
}

/// Read for each request: also one over a connection that is open already.
#[test]
fn a_runner_that_is_off_or_works_for_another_board_does_nothing() {
    let rig = Rig::new("off");
    let record = rig.dispatched();
    let device = rig.env.device().expect("device");
    let linked = rig.connect();
    let ask = |method: &str, ask: Value| {
        let params = json!({"link": linked.link, "ask": ask});
        linked.connection.call(method, params, WAIT)
    };
    let before = (rig.done(), rig.machine.hosts_made.load(Ordering::SeqCst));
    let refused = |expected: &str| {
        for (method, action) in rig.actions(&record) {
            let answer = ask(method, rig.signed(action).1);
            assert_eq!(code(&answer), Some(expected), "{method}: {answer:?}");
        }
        let ready = ask("launch-ready", json!({"project": APP, "base": null}));
        assert_eq!(code(&ready), Some(expected));
        let now = (rig.done(), rig.machine.hosts_made.load(Ordering::SeqCst));
        assert_eq!(now, before);
    };
    rig.settings("", &rig.root);
    refused("runner-off");
    rig.settings("enabled = false\nconfirm = false", &rig.root);
    refused("runner-off");
    rig.settings("enabled = true\nconfirm = false", &rig.root);
    rig.works_for("other-33333333", device);
    refused("other-home");
    std::fs::remove_file(rig.runner().join(crate::runner::RUNNER_FILE)).expect("remove");
    refused("other-home");
    // It joined another Home, or the same one as another device, and kept what it had as a runner.
    rig.works_for("board-11111111", device);
    for (board, device) in [
        ("other-33333333", device),
        ("board-11111111", Uuid::new_v4()),
    ] {
        rig.is_device_of(board, device);
        refused("other-home");
    }
    rig.works_for("board-11111111", device);
    let ready = ask("launch-ready", json!({"project": APP, "base": null}));
    assert_eq!(ready, Ok(json!("herdr")));
}

/// Without a word in `config.toml` whoever sits at the runner is asked, for each action, before
/// the approval is used up.
#[test]
fn whoever_sits_at_the_runner_is_asked_unless_the_config_says_otherwise() {
    let rig = Rig::new("confirm");
    rig.settings("enabled = true", &rig.root);
    let says = |what: Result<(), String>| *rig.machine.says.lock().expect("says") = what;
    let asked = || std::mem::take(&mut *rig.machine.asked.lock().expect("asked"));
    says(Err("no, thanks".into()));
    let refused = rig.dispatch(&mut rig.board(), false);
    assert_eq!(refusal(refused), "not-confirmed");
    assert_eq!(
        (asked(), rig.done().starts),
        (vec!["launch T1".to_string()], 0)
    );
    says(Ok(()));
    let record = rig.dispatched();
    assert_eq!(asked(), ["launch T1"]);
    for (method, action) in rig.actions(&record).into_iter().skip(1) {
        let (manifest, request) = rig.signed(action);
        let name = format!("{} T1", manifest.action.name());
        let before = rig.done();
        says(Err("not now".into()));
        let answer = rig.ask(method, request.clone());
        assert_eq!(code(&answer), Some("not-confirmed"), "{name}: {answer:?}");
        assert_eq!(rig.done(), before, "{name}");
        says(Ok(()));
        let answer = rig.ask(method, request.clone());
        answer.unwrap_or_else(|error| panic!("{name}: {error}"));
        assert_eq!(asked(), [name.clone(), name.clone()]);
        // One that comes again does nothing, and is nothing to ask about.
        if method == "launch" {
            rig.ask_next("ack-launch", json!(manifest.operation_id));
        }
        let _ = rig.ask(method, request);
        assert!(asked().is_empty(), "{name}");
    }
    let config = crate::agents::ConfigDocument::read(rig.runner());
    assert!(config.runner_settings().expect("settings").confirm);
}

/// The agent runs, and the word of that is lost. The next dispatch asks first and records it.
#[test]
fn a_launch_whose_answer_is_lost_is_found_and_not_repeated() {
    let rig = Rig::new("lost");
    *rig.machine.loses.lock().expect("loses") = Some("launch");
    let mut board = rig.board();
    let lost = rig.dispatch(&mut board, false);
    assert_eq!(refusal(lost), "unreachable");
    assert_eq!((rig.task().dispatch, rig.done().starts), (None, 1));
    let mut found = None;
    eventually("the server that launched lets go", || {
        found = rig.dispatch(&mut board, false).ok();
        found.is_some()
    });
    let found = found.expect("found");
    let warning = found.warning.expect("it says so");
    assert!(warning.contains("had started the agent"), "{warning}");
    assert_eq!(rig.done().starts, 1);
    assert_eq!(rig.task().dispatch, Some(found.record));
}

/// It never got there. The runner hears that it is over, so the request does nothing once it does.
#[test]
fn a_launch_request_that_was_given_up_does_nothing_when_it_arrives() {
    let rig = Rig::new("late");
    let (manifest, late) = rig.signed(rig.launch());
    let router = crate::dispatch::DispatchHost::router(&rig.board());
    let query = LaunchQuery {
        operation_id: manifest.operation_id,
        task: rig.task,
        number: 1,
        title: "Greet".into(),
    };
    let found = router.remote(&rig.env).lookup_launch(&query);
    assert_eq!(found, Ok(FoundLaunch::Nothing));
    let refused = rig.ask("launch", late);
    assert!(
        matches!(&refused, Err(CallError::Refused(error)) if error.message.contains("is over")),
        "{refused:?}"
    );
    assert_eq!(rig.done().starts, 0);
}

/// Nothing is known of its agent then: it is not gone, not launched again, not cleaned up after, and
/// nothing is kept for later.
#[test]
fn a_runner_that_is_away_is_out_of_reach_and_nothing_waits_for_it() {
    let rig = Rig::new("away");
    let record = rig.dispatched();
    *rig.machine.away.lock().expect("away") = true;
    let before = rig.done();
    let kind = HostKind::Standalone;
    let (route, check) = ask_after_agent(&rig.task(), kind, &mut rig.board());
    assert_eq!(route, StartRoute::Plain);
    assert!(matches!(check, AgentCheck::Unreachable { .. }), "{check:?}");
    let again = rig.dispatch(&mut rig.board(), true);
    assert_eq!(refusal(again), "unreachable");
    let mut state = rig.state();
    let cleaned = clean_with_host(&mut state, rig.task, kind, &mut rig.board());
    assert!(matches!(cleaned, Err(CleanupError::Host(_))), "{cleaned:?}");
    assert_eq!(rig.task().dispatch, Some(record));
    *rig.machine.away.lock().expect("away") = false;
    rig.connect();
    assert_eq!(rig.done(), before);
}

/// Only the owner in person gets a signature on the spot. Everyone else needs one that is there.
#[test]
fn a_launch_that_the_owner_did_not_ask_for_needs_an_approval_on_the_task() {
    let rig = Rig::new("agents");
    let refused = rig.dispatch(&mut rig.board_of(false), false);
    let text = refused.as_ref().expect_err("refused").to_string();
    assert_eq!(refusal(refused), "not-approved");
    assert!(text.contains("tsk approve T1"), "{text}");
    let approve = |state: &mut DomainState| {
        let manifest = state
            .manifest_for(rig.task, rig.launch())
            .expect("manifest");
        let signed = Some(rig.key.sign(&manifest));
        state.set_approval(rig.task, signed).expect("approve");
        manifest.operation_id
    };
    // One that was given before the task was edited is none.
    rig.change(|state| {
        approve(state);
        state.add_step(rig.task, "And wave").expect("step");
    });
    let refused = rig.dispatch(&mut rig.board_of(false), false);
    assert_eq!(refusal(refused), "not-approved");
    assert_eq!(rig.done().starts, 0);
    let mut operation = None;
    rig.change(|state| operation = Some(approve(state)));
    let launched = rig.dispatch(&mut rig.board_of(false), false);
    let launched = launched.expect("approved");
    assert_eq!(launched.record.operation_id, operation);
    assert_eq!(rig.task().approval, None, "it is used up");

    // Nor is the key any use to whoever is not the owner, where it is not.
    std::fs::remove_file(rig.store.path().join(crate::signing::OWNER_KEY_FILE)).expect("remove");
    let refused = rig.dispatch(&mut rig.board(), true);
    let text = refused.expect_err("refused").to_string();
    assert!(text.contains("your key is not on this machine"), "{text}");
}

#[test]
fn a_launch_is_from_the_commit_that_was_approved() {
    let rig = Rig::new("moved");
    let approved = rig.main_is_at();
    let (_, request) = rig.signed(rig.launch_from_here());
    git_ok(&rig.repo, &["commit", "-q", "--allow-empty", "-m", "more"]);
    let answer = rig.ask("launch", request.clone());
    assert_eq!(code(&answer), Some("base-moved"), "{answer:?}");
    assert_eq!((rig.done().starts, rig.done().worktrees), (0, 0));
    // It was refused for good, and does not come back to life once the branch is back there.
    let moved = rig.main_is_at();
    git_ok(&rig.repo, &["reset", "-q", "--hard", &approved]);
    let again = rig.ask("launch", request);
    assert_eq!(code(&again), Some("approval-used"), "{again:?}");
    assert_eq!((rig.done().starts, rig.done().worktrees), (0, 0));
    git_ok(&rig.repo, &["reset", "-q", "--hard", &moved]);
    // A board signs for the commit that the runner has at the time.
    rig.dispatched();
}

/// Only the project of a relaunch is checked against the allowed folders, so its worktree and its
/// workspace have to be that project's.
#[test]
fn a_relaunch_goes_nowhere_but_into_its_own_worktree() {
    let rig = Rig::new("foreign");
    let record = rig.dispatched();
    let operation = record.operation_id.expect("id");
    // Another repository's worktree, open in a workspace.
    let (other, foreign) = (rig.root.join("other"), rig.root.join("foreign"));
    git_ok(&rig.root, &["clone", "-q", "repo", "other"]);
    let at = foreign.to_str().expect("utf-8");
    git_ok(&other, &["worktree", "add", "-q", "-b", "theirs", at]);
    std::fs::create_dir_all(rig.root.join("home/herdr/w7")).expect("workspace");
    std::fs::write(rig.root.join("home/herdr/w7/path"), at).expect("workspace");
    let kept = run_of(&rig.runner(), operation)
        .expect("read")
        .expect("kept");
    let refused = [
        ("another repository's worktree", at, "w7"),
        (
            "the repository itself",
            rig.repo.to_str().expect("utf-8"),
            "w99",
        ),
        ("a workspace on another checkout", &record.worktree, "w7"),
    ];
    for (what, worktree, session) in refused {
        let mut changed = kept.clone();
        changed.record.worktree = worktree.into();
        changed.record.session = session.into();
        keep_run(&rig.runner(), changed).expect("keep");
        let answer = rig.dispatch(&mut rig.board(), true);
        assert_eq!(refusal(answer), "host-failed", "{what}");
        assert_eq!((rig.done().starts, rig.noted()), (1, None), "{what}");
    }
    keep_run(&rig.runner(), kept).expect("keep");
    let again = rig.dispatch(&mut rig.board(), true).expect("its own");
    assert_eq!(again.record.worktree, record.worktree);
    assert_eq!(rig.done().starts, 2);
}

/// It was typed into a pane that was there before, so nothing the machine could close would end
/// it. The request stays open until someone answers for the agent.
#[test]
fn a_relaunch_that_cannot_be_taken_back_is_said_to_run() {
    let rig = Rig::new("reused");
    let record = rig.dispatched();
    let [_, (_, relaunch), ..] = rig.actions(&record);
    let (manifest, request) = rig.signed(relaunch);
    let operation = json!(manifest.operation_id);
    let linked = rig.connect();
    let ask = |method: &str, ask: &Value| {
        let params = json!({"link": linked.link, "ask": ask});
        linked
            .connection
            .call(method, params, WAIT)
            .expect("an answer")
    };
    ask("launch", &request);
    let held = ask("undo-launch", &operation);
    drop(linked);
    let later = rig.ask_next("undo-launch", operation.clone());
    for left in [held, later] {
        assert_eq!(left["workspace_open"], true, "{left}");
        assert_eq!(left["what"], "the agent launched in workspace w1");
    }
    let found = rig.ask_next("lookup-launch", operation.clone());
    assert_eq!(found["launched"]["record"]["session"], "w1", "{found}");
    assert_eq!(
        (rig.done().starts, rig.noted()),
        (2, Some(manifest.operation_id))
    );
    rig.ask_next("ack-launch", operation);
    assert_eq!(rig.noted(), None);
}

/// The answer to the first look may be lost as well, so each look says the same until the board
/// has the worktree on record.
#[test]
fn a_worktree_without_an_agent_is_found_until_it_is_on_record() {
    let rig = Rig::new("orphan");
    let (manifest, worktree) = rig.cut_off(LaunchStage::Creating, None);
    let operation = json!(manifest.operation_id);
    let at = worktree.to_str().expect("utf-8");
    for _ in 0..2 {
        let found = rig.ask_next("lookup-launch", operation.clone());
        let record = &found["worktree"]["record"];
        assert_eq!(record["worktree"], at, "{found}");
        assert_eq!(record["session"], "w1", "{found}");
    }
    // The request itself is over, however late it arrives.
    let late = rig.ask("launch", rig.request(&rig.key.sign(&manifest)));
    assert_eq!(code(&late), Some("approval-used"), "{late:?}");
    assert_eq!(rig.noted(), Some(manifest.operation_id));
    rig.ask_next("ack-launch", operation);
    assert_eq!((rig.noted(), rig.done().starts), (None, 0));
    assert!(worktree.exists(), "the board's to clean up now");
}

/// The launch went on in the worktree of one that was cut off before it, and was cut off too. It
/// made only the workspace, yet nothing has the worktree on record.
#[test]
fn a_worktree_two_cut_off_launches_shared_is_taken_back_whole() {
    let rig = Rig::new("shared");
    let undo = LaunchUndo {
        project: rig.repo.clone(),
        created: Created::Workspace,
        resumed: true,
    };
    let (manifest, worktree) = rig.cut_off(LaunchStage::Created, Some(undo));
    let left = rig.ask_next("undo-launch", json!(manifest.operation_id));
    assert_eq!(left, Value::Null);
    assert!(!worktree.exists());
    assert_eq!(git_ok(&rig.repo, &["branch", "--list", "tsk/*"]), "");
    assert_eq!((rig.noted(), rig.done().starts), (None, 0));
}

/// A word about a request the board gave up arrives while the answer to a later one is lost.
#[test]
fn an_old_request_says_nothing_about_a_newer_launch() {
    let rig = Rig::new("stale");
    let (old, _) = rig.signed(rig.launch());
    let (new, request) = rig.signed(rig.launch());
    let (old, new) = (json!(old.operation_id), new.operation_id);
    let linked = rig.connect();
    let ask = |method: &str, ask: Value| {
        let params = json!({"link": linked.link, "ask": ask});
        let answer = linked.connection.call(method, params, WAIT);
        answer.unwrap_or_else(|error| panic!("{method}: {error}"))
    };
    ask("launch", request);
    let stale = |ask: &dyn Fn(&str, Value) -> Value| {
        assert_eq!(ask("lookup-launch", old.clone()), json!("nothing"));
        assert_eq!(ask("ack-launch", old.clone()), Value::Null);
        assert_eq!(ask("undo-launch", old.clone()), Value::Null);
        assert_eq!(rig.noted(), Some(new), "the newer one's note stays");
    };
    // Over the connection that still holds the newer launch, and then over others.
    stale(&ask);
    drop(linked);
    stale(&|method, ask| rig.ask_next(method, ask));

    let found = rig.ask_next("lookup-launch", json!(new));
    let worktree = found["launched"]["record"]["worktree"].as_str();
    assert!(Path::new(worktree.expect("found")).exists(), "{found}");
    assert_eq!(rig.done().starts, 1);
    rig.ask_next("ack-launch", json!(new));
    assert_eq!(rig.noted(), None);
}

#[test]
fn branches_and_bases_are_those_of_the_repository_there() {
    let rig = Rig::new("branches");
    git_ok(&rig.repo, &["branch", "release"]);
    let router = crate::dispatch::DispatchHost::router(&rig.board());
    let (there, app) = (router.remote(&rig.env), Path::new(APP));
    let branches = there.branches(app).expect("branches");
    assert_eq!(branches.names, ["main", "release"]);
    assert_eq!(branches.default, None, "it has no origin");
    assert_eq!(there.knows_base(app, "release"), BaseWord::Known);
    let BaseWord::Unknown(why) = there.knows_base(app, "nope") else {
        panic!("taken");
    };
    assert!(why.contains("unknown base branch nope"), "{why}");
    // It has no such project, which says nothing about the base.
    let word = there.knows_base(Path::new("/w/other"), "nope");
    assert_eq!(word, BaseWord::Nobody);
    let base = there.resolve_base(app, Some("release")).expect("resolve");
    let release = git_ok(&rig.repo, &["rev-parse", "release"]);
    assert_eq!(base.commit, Some(release));
    let runner = read_runner(&rig.runner()).expect("read").expect("runner");
    assert_eq!(EnvId::of_device(runner.device_id), rig.env);
}

/// Hands out one approval, whatever became of the task since.
struct Given {
    manifest: LaunchManifest,
    signed: SignedManifest,
    store: PathBuf,
}

impl Approver for Given {
    fn approve(
        &self,
        _: Option<Uuid>,
        _: ApprovedAction,
        _: bool,
    ) -> Result<Approved, NotApproved> {
        let board = TaskStore::new(&self.store).load().expect("load");
        let task = board.get(self.manifest.task_id).expect("task");
        Ok(Approved {
            manifest: self.manifest.clone(),
            signed: self.signed.clone(),
            execution_generation: task.execution_generation,
        })
    }

    fn is_over(&self, _: Uuid, _: Uuid) {}
}

impl Rig {
    /// Have what `action` names done through `router`, as a board does. Says why it was not.
    fn do_through(
        &self,
        router: &ExecutionRouter,
        record: &Dispatch,
        action: &ApprovedAction,
    ) -> String {
        let mut host = SystemDispatchHost::in_state_dir(self.store.path())
            .on(HostKind::Standalone)
            .routing(router.clone());
        let mut there = router.remote(&self.env);
        let message = |text: &str| AgentMessage {
            record: record.clone(),
            agent: String::new(),
            pane: String::new(),
            label: None,
            text: text.into(),
        };
        let kind = HostKind::Standalone;
        match action {
            ApprovedAction::Launch { .. } | ApprovedAction::Relaunch { .. } => {
                let again = matches!(action, ApprovedAction::Relaunch { .. });
                let file = self.store.path().join("tsk.json");
                let board = std::fs::read(&file).expect("board");
                if !again {
                    // Never dispatched, as far as this board knows.
                    let mut document: Value = serde_json::from_slice(&board).expect("document");
                    document["tasks"][0]["dispatch"] = Value::Null;
                    std::fs::write(&file, document.to_string()).expect("board");
                }
                let mut state = self.state();
                let profiles = AgentProfiles::load(self.store.path()).expect("profiles");
                let done = run_with_host(&mut state, self.task, &profiles, again, kind, &mut host);
                std::fs::write(&file, board).expect("board");
                done.err().map(|error| error.to_string())
            }
            ApprovedAction::Deliver { text, .. } => match there.deliver(&message(text)) {
                Delivery::Refused(why) => Some(why),
                _ => None,
            },
            ApprovedAction::Clean { .. } => {
                let mut state = self.state();
                let done = clean_with_host(&mut state, self.task, kind, &mut host);
                done.err().map(|error| error.to_string())
            }
            ApprovedAction::MergePr { .. } => {
                let row = self.row(record);
                let done = there.merge_pr(&row, crate::agents::MergeMethod::Squash);
                done.err().map(|error| error.message())
            }
        }
        .unwrap_or_else(|| panic!("{} was done", action.name()))
    }

    fn row(&self, record: &Dispatch) -> MergeRow {
        MergeRow {
            task_id: self.task,
            number: 1,
            project: APP.into(),
            record: record.clone(),
        }
    }

    fn script_gh(&self, look: usize, does: &str) {
        std::fs::write(self.root.join(format!("view-{look}")), does).expect("script");
    }
}

/// Only the pull request and the commit that the owner signed are merged. A look that fails, that
/// finds something else, or that is out of date a moment later merges nothing.
#[test]
fn a_merge_is_of_the_signed_commit_or_not_at_all() {
    let looks: [(&str, &str); 5] = [
        ("the look fails", "exit 1"),
        (
            "there is no pull request",
            "echo 'no pull requests found' >&2; exit 1",
        ),
        ("it is another pull request", "number=43"),
        (
            "it is at another commit",
            "head=0000000000000000000000000000000000000000",
        ),
        // What it says was true, and is not any more by the time it is read.
        ("the branch moves on right after", MOVES),
    ];
    const MOVES: &str = "new=$(git -C \"$d/repo\" commit-tree -p \"$3\" -m more \"$3^{tree}\")\n\
                         git -C \"$d/repo\" update-ref \"refs/heads/$3\" \"$new\"";
    for (what, does) in looks {
        let rig = Rig::new("merge-looks");
        let record = rig.dispatched();
        let [.., (_, merge), _] = rig.actions(&record);
        let (manifest, request) = rig.signed(merge);
        rig.script_gh(1, does);
        let answer = rig.ask("merge-pr", request.clone()).expect("an answer");
        assert!(answer.get("Err").is_some(), "{what}: {answer}");
        assert!(!rig.root.join("merging").exists(), "{what}");
        // And with that the approval is over, also once a look would find what was signed.
        let again = rig.ask("merge-pr", request);
        assert_eq!(code(&again), Some("approval-used"), "{what}: {again:?}");
        assert!(rig.is_used(&manifest) && !rig.root.join("merging").exists());
    }

    // The board looks first, and signs for what it found. The branch goes on before the runner
    // looks.
    let rig = Rig::new("merge-moves");
    let record = rig.dispatched();
    rig.script_gh(2, &format!("{MOVES}\nhead=$new"));
    let router = crate::dispatch::DispatchHost::router(&rig.board());
    let squash = crate::agents::MergeMethod::Squash;
    let merged = router.remote(&rig.env).merge_pr(&rig.row(&record), squash);
    assert!(merged.is_err(), "{merged:?}");
    assert!(!rig.root.join("merging").exists());
}

/// The answer to the first is on its way when it comes again, over another connection.
#[test]
fn a_request_that_comes_twice_at_once_is_done_once() {
    let rig = Rig::new("twice");
    let record = rig.dispatched();
    let [.., (_, merge), _] = rig.actions(&record);
    let (_, request) = rig.signed(merge);
    std::fs::write(rig.root.join("gate"), "").expect("gate");
    let arrived = rig.machine.arrived.load(Ordering::SeqCst);
    std::thread::scope(|scope| {
        let ask = || rig.ask("merge-pr", request.clone());
        let first = scope.spawn(ask);
        eventually("gh merges", || rig.root.join("merging").exists());
        let second = scope.spawn(ask);
        eventually("it came again", || {
            rig.machine.arrived.load(Ordering::SeqCst) == arrived + 2
        });
        // Long enough for a second gh to say that it merges.
        std::thread::sleep(Duration::from_millis(200));
        std::fs::remove_file(rig.root.join("gate")).expect("gate");
        let first = first.join().expect("first").expect("merged");
        assert!(first.get("Ok").is_some(), "{first}");
        assert_eq!(second.join().expect("second"), Ok(first));
    });
    let merging = std::fs::read_to_string(rig.root.join("merging")).expect("gh");
    assert_eq!(merging.lines().count(), 1, "{merging}");
}

/// Cut off between the approval and the launch: nobody can tell from that whether an agent runs, so
/// nothing is launched, and the board is not told that nothing was.
#[test]
fn a_launch_that_was_cut_off_is_asked_after_and_never_made_again() {
    let rig = Rig::new("cut-off-launch");
    let (manifest, request) = rig.signed(rig.launch());
    use_approval(&rig.runner(), &manifest).expect("use");
    let answer = rig.ask("launch", request);
    assert_eq!(code(&answer), Some("internal"), "{answer:?}");
    assert_eq!((rig.done().starts, rig.done().worktrees), (0, 0));
}

/// The question was open when the connection ended. Nobody waits for the answer any more, and Home
/// may have asked for something else since.
#[test]
fn an_answer_that_comes_after_the_connection_is_gone_does_nothing() {
    let rig = Rig::new("late-yes");
    let record = rig.dispatched();
    rig.settings("enabled = true", &rig.root);
    for (method, action) in rig.actions(&record).into_iter().skip(1) {
        let (manifest, request) = rig.signed(action);
        let (name, before) = (manifest.action.name(), rig.done());
        // The runner connected again.
        let (links, last) = (rig.machine.links.clone(), rig.machine.clone());
        rig.meanwhile(move |live| {
            assert!(live());
            links.ended();
            last.link.fetch_add(1, Ordering::SeqCst);
            last.connect(&EnvId::parse("mini-22222222").expect("id"))
                .expect("connect");
            assert!(!live(), "the question is over");
        });
        let answer = rig.ask(method, request.clone());
        assert_eq!(code(&answer), Some("stale-link"), "{name}: {answer:?}");
        assert!(!rig.is_used(&manifest), "{name}");
        // Home is gone, and the runner has not connected again.
        let linked = Arc::new(rig.connect());
        let (gone, (noticed, notices)) = (Arc::clone(&linked), std::sync::mpsc::channel());
        rig.meanwhile(move |live| {
            gone.connection.peer().close();
            eventually("it is noticed", || !live());
            noticed.send(()).expect("test");
        });
        let params = json!({"link": linked.link, "ask": request});
        let answer = linked.connection.call(method, params, WAIT);
        assert!(answer.is_err(), "{name}: {answer:?}");
        notices.recv_timeout(WAIT).expect("noticed");
        // It has given up on the first by the time that it answers another.
        eventually("the approval is free", || {
            let answer = rig.ask("launch-ready", json!({"project": APP, "base": null}));
            answer.is_ok()
        });
        assert!(!rig.is_used(&manifest), "{name}");
        assert_eq!(rig.done(), before, "{name}");
        // None of that used it up.
        let answer = rig.ask(method, request);
        assert!(answer.is_ok(), "{name}: {answer:?}");
        if method == "launch" {
            rig.ask_next("ack-launch", json!(manifest.operation_id));
        }
    }
}

/// A person may take their time, and change what this machine allows while they think.
#[test]
fn what_allowed_it_is_looked_at_again_after_the_question() {
    let rig = Rig::new("second-look");
    let record = rig.dispatched();
    let asks = "enabled = true";
    let elsewhere = rig.root.join("elsewhere");
    git_ok(&rig.root, &["clone", "-q", "repo", "elsewhere"]);
    let (dir, device) = (rig.runner(), rig.env.device().expect("device"));
    let untrust = |dir: &Path| {
        Trust::change(dir, |trust| trust.keys.clear()).expect("trust");
    };
    type Undo<'r> = Box<dyn Fn() + 'r>;
    let key = rig.key.public();
    let config = std::fs::read_to_string(dir.join("config.toml")).expect("config");
    let off = config.replace("enabled = true\nconfirm = false", "enabled = false");
    let outside = config.replace("allowed_roots = [\"", "allowed_roots = [\"/nonexistent");
    let place = |to: PathBuf| {
        move |dir: &Path| {
            let change = |trust: &mut Trust| trust.projects.insert(APP.into(), to.clone());
            Trust::change(dir, change).expect("trust");
        }
    };
    type Happens = Arc<dyn Fn(&Path) + Send + Sync>;
    let write = |config: String| -> Happens {
        Arc::new(move |dir: &Path| {
            std::fs::write(dir.join("config.toml"), &config).expect("config");
        })
    };
    let left: Happens = Arc::new(|dir: &Path| {
        std::fs::remove_file(dir.join(crate::runner::RUNNER_FILE)).expect("remove");
    });
    let cases: [(&str, &str, Happens, Undo); 5] = [
        (
            "the key is not trusted any more",
            "not-approved",
            Arc::new(untrust),
            Box::new(|| {
                let change = |trust: &mut Trust| trust.keys.push(key.clone());
                Trust::change(&rig.runner(), change).expect("trust");
            }),
        ),
        (
            "it runs no agents",
            "runner-off",
            write(off),
            Box::new(|| {}),
        ),
        (
            "the folder is not allowed",
            "not-allowed",
            write(outside),
            Box::new(|| {}),
        ),
        (
            "the project is elsewhere",
            "not-allowed",
            Arc::new(place(elsewhere)),
            Box::new(|| rig.place(rig.repo.clone())),
        ),
        (
            "it is no runner of that board",
            "other-home",
            left,
            Box::new(|| rig.works_for("board-11111111", device)),
        ),
    ];
    for (what, expected, happens, undo) in cases {
        for (method, action) in rig.actions(&record) {
            rig.settings(asks, &rig.root);
            let (manifest, request) = rig.signed(action);
            let (name, before) = (manifest.action.name(), rig.done());
            let (happens, there) = (Arc::clone(&happens), dir.clone());
            rig.meanwhile(move |_| happens(&there));
            let answer = rig.ask(method, request);
            assert_eq!(code(&answer), Some(expected), "{what}, {name}: {answer:?}");
            assert!(!rig.is_used(&manifest), "{what}, {name}");
            assert_eq!(rig.done(), before, "{what}, {name}");
            undo();
        }
    }
}

/// The board counts on the commit that the owner looked at, also where an earlier launch left its
/// worktree.
#[test]
fn a_cut_off_launch_is_continued_at_the_approved_commit_only() {
    let commit = |at: &Path| {
        git_ok(at, &["commit", "-q", "--allow-empty", "-m", "more"]);
    };
    type Moves = fn(&Rig, &Path, &dyn Fn(&Path));
    let moves: [(&str, Moves); 2] = [
        (
            "its base moved on, and was approved there",
            |rig, _, commit| {
                commit(&rig.repo);
            },
        ),
        ("something was committed in it", |_, worktree, commit| {
            commit(worktree);
        }),
    ];
    for (what, moves) in moves {
        let rig = Rig::new("continued-elsewhere");
        let (_, worktree) = rig.cut_off(LaunchStage::Created, None);
        moves(&rig, &worktree, &commit);
        let at = git_ok(&worktree, &["rev-parse", "HEAD"]);
        let (_, request) = rig.signed(rig.launch_from_here());
        let answer = rig.ask("launch", request);
        assert_eq!(code(&answer), Some("base-moved"), "{what}: {answer:?}");
        assert_eq!(rig.done().starts, 0, "{what}");
        assert_eq!(git_ok(&worktree, &["rev-parse", "HEAD"]), at, "{what}");
    }
    let rig = Rig::new("continued");
    let (_, worktree) = rig.cut_off(LaunchStage::Created, None);
    let (_, request) = rig.signed(rig.launch_from_here());
    let launched = rig.ask("launch", request).expect("launched");
    let at = worktree.to_str().expect("utf-8");
    assert_eq!(launched["record"]["worktree"], at, "{launched}");
    assert_eq!((rig.done().starts, rig.done().worktrees), (1, 1));
}

/// Allowed when it was dispatched, and not any more: nothing is done there, and nothing is told of it.
#[test]
fn a_dispatch_whose_project_is_not_allowed_any_more_is_left_alone() {
    let rig = Rig::new("revoked-place");
    let record = rig.dispatched();
    let elsewhere = rig.root.join("elsewhere");
    git_ok(&rig.root, &["clone", "-q", "repo", "elsewhere"]);
    let dispatch = json!({"dispatch": record.operation_id, "fetch": false});
    let refused = |what: &str| {
        let before = rig.done();
        for (method, action) in rig.actions(&record).into_iter().skip(1) {
            let (manifest, request) = rig.signed(action);
            let answer = rig.ask(method, request);
            let name = manifest.action.name();
            assert_eq!(
                code(&answer),
                Some("not-allowed"),
                "{what}, {name}: {answer:?}"
            );
        }
        for method in ["inspect-cleanup", "probe-pr"] {
            let answer = rig.ask(method, dispatch.clone());
            assert_eq!(
                code(&answer),
                Some("not-allowed"),
                "{what}, {method}: {answer:?}"
            );
        }
        assert_eq!(rig.done(), before, "{what}");
        assert!(Path::new(&record.worktree).exists(), "{what}");
    };
    let nowhere = rig.root.join("home");
    rig.settings("enabled = true\nconfirm = false", &nowhere);
    refused("its folder is not allowed");
    for method in ["branches", "resolve-base", "validate-base"] {
        let answer = rig.ask(method, json!({"project": APP, "base": "main"}));
        assert_eq!(code(&answer), Some("not-allowed"), "{method}: {answer:?}");
    }
    rig.settings("enabled = true\nconfirm = false", &rig.root);
    rig.place(elsewhere);
    refused("its name is another directory's");
    rig.place(rig.repo.clone());
    let answer = rig.ask("inspect-cleanup", dispatch);
    assert!(answer.is_ok(), "{answer:?}");
}

/// Nobody signed that. So a launch whose answer was lost keeps its agent and its worktree, whoever
/// asks to take it back, and stays to be found.
#[test]
fn a_launch_that_started_its_agent_is_not_taken_back() {
    let rig = Rig::new("not-taken-back");
    let (manifest, request) = rig.signed(rig.launch());
    let operation = json!(manifest.operation_id);
    *rig.machine.loses.lock().expect("loses") = Some("launch");
    assert!(rig.ask("launch", request).is_err(), "its answer is lost");
    let before = rig.done();
    assert_eq!((before.starts, before.worktrees), (1, 1));
    let agent = |rig: &Rig| rig.root.join("home/herdr/w1/agent").exists();
    for _ in 0..2 {
        let left = rig.ask_next("undo-launch", operation.clone());
        assert_eq!(left["what"], "the agent launched in workspace w1", "{left}");
        assert_eq!(left["worktree"], true, "{left}");
        assert_eq!(rig.done(), before);
        assert!(agent(&rig));
    }
    let found = rig.ask_next("lookup-launch", operation.clone());
    assert_eq!(found["launched"]["record"]["session"], "w1", "{found}");
    rig.ask_next("ack-launch", operation.clone());
    let after = rig.ask("undo-launch", operation);
    assert!(after.is_err(), "it is on record: {after:?}");
    assert_eq!(rig.done(), before);
    assert!(agent(&rig));
}

/// The agent runs, and noting that failed. The board hears that nothing is certain, asks again, and
/// has the launch on record then.
#[test]
fn an_agent_that_could_not_be_noted_is_never_told_as_not_launched() {
    let rig = Rig::new("not-noted");
    let runs = rig.runner().join("runner-dispatches.json");
    std::fs::create_dir(&runs).expect("in the way");
    let mut board = rig.board();
    let answer = rig.dispatch(&mut board, false);
    assert_eq!(refusal(answer), "unreachable");
    assert_eq!((rig.task().dispatch, rig.done().starts), (None, 1));
    std::fs::remove_dir(&runs).expect("out of the way");
    let mut found = None;
    eventually("the server that launched lets go", || {
        found = rig.dispatch(&mut board, false).ok();
        found.is_some()
    });
    assert_eq!(rig.done().starts, 1);
    assert_eq!(rig.task().dispatch, Some(found.expect("found").record));
}

/// A person takes the folder away as the agent starts. What was launched is on record all the same.
#[test]
fn a_launch_is_on_record_where_it_was_made() {
    let rig = Rig::new("moved-under");
    let config = rig.runner().join("config.toml");
    let script = std::fs::read_to_string(rig.root.join("agent")).expect("agent");
    let closes = format!(
        "sed -i.old 's#allowed_roots = .*#allowed_roots = []#' '{}'\n{script}",
        config.display()
    );
    std::fs::write(rig.root.join("agent"), closes).expect("agent");
    let record = rig.dispatched();
    let ready = rig.ask("launch-ready", json!({"project": APP, "base": null}));
    assert_eq!(code(&ready), Some("not-allowed"));
    let run = run_of(&rig.runner(), record.operation_id.expect("id")).expect("read");
    assert_eq!(run.expect("kept").project, rig.repo);
}

/// The word on the task is no good any more once the runner said so, and the owner is asked for
/// another. One that was never looked at stays.
#[test]
fn an_approval_that_is_refused_for_good_leaves_the_task() {
    let rig = Rig::new("refused-for-good");
    let agent = |rig: &Rig| refusal(rig.dispatch(&mut rig.board_of(false), false));
    let approved = |rig: &Rig| rig.task().approval.is_some();
    // The runner is away, and then nobody there agrees.
    rig.approve(rig.launch_from_here());
    *rig.machine.away.lock().expect("away") = true;
    assert_eq!((agent(&rig), approved(&rig)), ("unreachable", true));
    *rig.machine.away.lock().expect("away") = false;
    rig.settings("enabled = true", &rig.root);
    *rig.machine.says.lock().expect("says") = Err("not now".into());
    assert_eq!((agent(&rig), approved(&rig)), ("not-confirmed", true));
    rig.settings("enabled = true\nconfirm = false", &rig.root);
    // The base moved on.
    git_ok(&rig.repo, &["commit", "-q", "--allow-empty", "-m", "more"]);
    assert_eq!((agent(&rig), approved(&rig)), ("base-moved", false));
    assert_eq!(agent(&rig), "not-approved");
    // It was used before.
    let used = rig.approve(rig.launch_from_here());
    use_approval(&rig.runner(), &used).expect("use");
    crate::runner::note_answer(&rig.runner(), &used, &json!("over")).expect("note");
    assert_eq!((agent(&rig), approved(&rig)), ("approval-used", false));
    // The runner trusts another key by now.
    rig.approve(rig.launch_from_here());
    Trust::change(&rig.runner(), |trust| trust.keys.clear()).expect("trust");
    assert_eq!((agent(&rig), approved(&rig)), ("not-approved", false));
    assert_eq!(rig.done().starts, 0);
}

/// The request never arrived, and the board asked after it: from then on the runner takes no such
/// request, so the approval that it names is gone from the task as well.
#[test]
fn an_approval_goes_with_the_request_that_was_given_up() {
    let rig = Rig::new("given-up");
    let approved = rig.approve(rig.launch_from_here());
    *rig.machine.drops.lock().expect("drops") = Some("launch");
    let mut board = rig.board_of(false);
    assert_eq!(refusal(rig.dispatch(&mut board, false)), "unreachable");
    assert!(rig.task().approval.is_some(), "it may be on its way");
    let next = rig.dispatch(&mut board, false);
    assert_eq!(refusal(next), "not-approved");
    assert_eq!(rig.task().approval, None);
    let late = rig.ask("launch", rig.request(&rig.key.sign(&approved)));
    assert!(late.is_err(), "{late:?}");
    // The owner's next word is for a request of its own.
    rig.approve(rig.launch_from_here());
    rig.dispatch(&mut board, false).expect("dispatch");
    assert_eq!(rig.done().starts, 1);
}

/// It was there and said no, which is another thing than a machine that is away.
#[test]
fn a_message_that_is_refused_says_why() {
    let rig = Rig::new("refused-message");
    let record = rig.dispatched();
    rig.settings("enabled = true", &rig.root);
    *rig.machine.says.lock().expect("says") = Err("the person there said no".into());
    let message = AgentMessage {
        record,
        agent: String::new(),
        pane: String::new(),
        label: None,
        text: "[tsk T1 reply] Go on".into(),
    };
    let router = crate::dispatch::DispatchHost::router(&rig.board());
    let sent = router.remote(&rig.env).deliver(&message);
    assert!(
        matches!(&sent, Delivery::Refused(why) if why.contains("the person there said no")),
        "{sent:?}"
    );
    let line = crate::dispatch::delivery_message("started", "implementer", "reply", &sent);
    assert!(
        line.starts_with("started · reply kept on the task, not sent: "),
        "{line}"
    );
    assert!(line.contains("the person there said no"), "{line}");
    *rig.machine.away.lock().expect("away") = true;
    let router = crate::dispatch::DispatchHost::router(&rig.board());
    let sent = router.remote(&rig.env).deliver(&message);
    assert!(matches!(sent, Delivery::Unreachable(_)), "{sent:?}");
    assert_eq!(rig.done().prompts, 0);
}

/// Without the key Home has only what is on the task, and that is for one dispatch, one pull request
/// and one commit. Nothing goes to the runner for any other.
#[test]
fn a_home_without_the_key_asks_only_for_what_was_approved() {
    let rig = Rig::new("keyless");
    let record = rig.dispatched();
    let dispatch = record.operation_id.expect("id");
    let head = git_ok(&rig.repo, &["rev-parse", &record.branch]);
    let brief = Brief::of(&rig.task());
    let kind = HostKind::Standalone;
    let squash = crate::agents::MergeMethod::Squash;
    // As Home has it on the task, whoever put it there.
    let approve = |action: ApprovedAction| {
        let mut manifest = rig.manifest(ApprovedAction::Clean { dispatch });
        manifest.action = action;
        let signed = Some(rig.key.sign(&manifest));
        rig.change(|state| {
            state.set_approval(rig.task, signed).expect("approve");
        });
        manifest
    };
    let relaunches = || {
        let done = rig.dispatch(&mut rig.board_of(false), true);
        done.err().map(|error| error.to_string())
    };
    let merges = || {
        let router = crate::dispatch::DispatchHost::router(&rig.board_of(false));
        let mut there = router.remote(&rig.env);
        let done = there.merge_pr(&rig.row(&record), squash);
        done.err().map(|error| error.message())
    };
    let cleans = || {
        let mut state = rig.state();
        let done = clean_with_host(&mut state, rig.task, kind, &mut rig.board_of(false));
        done.err().map(|error| error.to_string())
    };
    let other = Uuid::new_v4();
    let merge = |dispatch, pr, head: &str| ApprovedAction::MergePr {
        dispatch,
        pr,
        head: head.into(),
        way: MergeWay::Squash,
    };
    let relaunch = |dispatch| ApprovedAction::Relaunch {
        dispatch,
        brief: brief.clone(),
    };
    type Does<'a> = &'a dyn Fn() -> Option<String>;
    let cases: [(&str, Does, Vec<ApprovedAction>); 3] = [
        (
            "--again",
            &relaunches,
            vec![relaunch(other), merge(dispatch, 42, &head)],
        ),
        (
            "--merge",
            &merges,
            vec![
                merge(other, 42, &head),
                merge(dispatch, 43, &head),
                merge(dispatch, 42, &"0".repeat(40)),
                ApprovedAction::Clean { dispatch },
            ],
        ),
        (
            "--clean",
            &cleans,
            vec![
                ApprovedAction::Clean { dispatch: other },
                relaunch(dispatch),
            ],
        ),
    ];
    let before = rig.done();
    for (flag, does, wrong) in &cases {
        for action in wrong {
            let manifest = approve(action.clone());
            let why = does().unwrap_or_else(|| panic!("{flag} with {action:?}"));
            assert!(
                why.contains(&format!("tsk approve T1 {flag}")),
                "{flag}: {why}"
            );
            assert!(!rig.is_used(&manifest), "{flag}");
        }
    }
    assert_eq!(rig.done(), before);
    // And each with its own, the merge before what takes the worktree away.
    approve(merge(dispatch, 42, &head));
    assert_eq!(merges(), None);
    approve(ApprovedAction::Clean { dispatch });
    assert_eq!(cleans(), None);
    let done = Done {
        worktrees: 0,
        merged: true,
        ..before
    };
    assert_eq!(rig.done(), done);
}

/// The board could not save what was launched. The agent stays, and the next dispatch has it on record.
#[test]
fn a_launch_that_the_board_could_not_save_is_found_by_the_next() {
    let rig = Rig::new("unsaved");
    let (state, mut board) = (rig.state(), rig.board());
    let profiles = AgentProfiles::load(rig.store.path()).expect("profiles");
    let kind = HostKind::Standalone;
    let job = check_with_host(&state, rig.task, &profiles, false, kind, &mut board);
    let launch = launch_with_host(&job.expect("ready"), None, &mut board).expect("launched");
    let record = launch.record.clone();
    let full = crate::store::StoreError::Restored;
    let said = crate::dispatch::unrecorded_save(&mut board, &launch, &full).to_string();
    assert!(
        said.contains("the agent launched in workspace w1"),
        "{said}"
    );
    assert!(said.contains("the agent may still run"), "{said}");
    drop(launch);
    assert_eq!((rig.done().starts, rig.done().worktrees), (1, 1));
    let found = rig.dispatch(&mut board, false).expect("found");
    assert!(found
        .warning
        .is_some_and(|it| it.contains("had started the agent")));
    assert_eq!(rig.done().starts, 1);
    assert_eq!(rig.task().dispatch, Some(record));
}
