//! What a machine keeps that runs agents for a board on another one: how it proves who it is, whom
//! and what it works for, which approvals are used up, and what it launched. Each in a private file
//! of its own, and none of it is Home's to say.

use std::collections::BTreeMap;
use std::fs;
use std::io::{self, Seek, SeekFrom, Write};
use std::path::{Path, PathBuf};

use serde::{Deserialize, Serialize};
use serde_json::Value;
use uuid::Uuid;

use crate::agents::write_secret_file;
use crate::backup::with_lock_file;
use crate::device::Secret;
use crate::devices::{check_version, read, write, HomeCredentials, VERSION};
use crate::domain::{Dispatch, EnvId, LaunchManifest};
use crate::signing::OwnerPublicKey;

/// On a runner: its credential, which is not the one of the board in `home.json`.
pub const RUNNER_FILE: &str = "runner.json";

/// On a runner: the owner keys it goes by, and where its projects are.
pub const TRUST_FILE: &str = "runner-trust.json";

/// On a runner: every approval that was ever used here.
pub const APPROVALS_FILE: &str = "runner-approvals.jsonl";

/// On a runner: the dispatches that are here.
pub const RUNS_FILE: &str = "runner-dispatches.json";

/// Held for every change of these files.
const FILES_LOCK: &str = "runner-files.lock";

/// Held by the one process that runs agents from here.
const RUNNING_LOCK: &str = "runner.lock";

/// On Home, with the id of the device: the way to a runner that is connected.
const DOOR_PREFIX: &str = "runner-door-";

pub(crate) fn is_private_state_name(name: &str) -> bool {
    [
        RUNNER_FILE,
        TRUST_FILE,
        APPROVALS_FILE,
        RUNS_FILE,
        FILES_LOCK,
        RUNNING_LOCK,
    ]
    .contains(&name)
        || name.starts_with(DOOR_PREFIX)
}

/// What proves that this machine is a runner. How to get to its Home is in `home.json`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct RunnerCredentials {
    pub version: u32,
    pub home_id: EnvId,
    pub board_generation: Uuid,
    pub device_id: Uuid,
    pub token: Secret,
}

impl RunnerCredentials {
    pub const VERSION: u32 = VERSION;

    /// Whether they are those of the very device that this machine is by `home`, on the same board.
    pub fn is_of(&self, home: &HomeCredentials) -> bool {
        (&self.home_id, self.board_generation, self.device_id)
            == (&home.home_id, home.board_generation, home.device_id)
    }
}

pub fn read_runner(state_dir: &Path) -> io::Result<Option<RunnerCredentials>> {
    let runner: Option<RunnerCredentials> = read(state_dir, RUNNER_FILE)?;
    if let Some(runner) = &runner {
        check_version(RUNNER_FILE, runner.version)?;
    }
    Ok(runner)
}

pub fn write_runner(state_dir: &Path, runner: &RunnerCredentials) -> io::Result<()> {
    changing(state_dir, || write(state_dir, RUNNER_FILE, runner))
}

/// Run `body` as the only runner of this machine, or fail at once while another is.
pub fn while_running<T>(state_dir: &Path, body: impl FnOnce() -> T) -> io::Result<T> {
    with_lock_file(state_dir, RUNNING_LOCK, false, || Ok(body()))
}

fn changing<T>(state_dir: &Path, body: impl FnOnce() -> io::Result<T>) -> io::Result<T> {
    with_lock_file(state_dir, FILES_LOCK, true, body)
}

/// Whom and what this machine works for, as a person said it here.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Trust {
    version: u32,
    pub keys: Vec<OwnerPublicKey>,
    /// The directory of each project, by what the board calls it.
    pub projects: BTreeMap<String, PathBuf>,
}

impl Trust {
    pub fn read(state_dir: &Path) -> io::Result<Self> {
        let trust: Option<Self> = read(state_dir, TRUST_FILE)?;
        let Some(trust) = trust else {
            return Ok(Self {
                version: VERSION,
                keys: Vec::new(),
                projects: BTreeMap::new(),
            });
        };
        check_version(TRUST_FILE, trust.version)?;
        Ok(trust)
    }

    /// Have `change` made to what is there.
    pub fn change<T>(state_dir: &Path, change: impl FnOnce(&mut Self) -> T) -> io::Result<T> {
        changing(state_dir, || {
            let mut trust = Self::read(state_dir)?;
            let done = change(&mut trust);
            write(state_dir, TRUST_FILE, &trust)?;
            Ok(done)
        })
    }
}

#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct Used {
    manifest: LaunchManifest,
    /// What came of it, once that is known.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    answer: Option<Value>,
}

/// Whether an approval may still be used.
#[derive(Debug, Clone, PartialEq)]
pub enum Use {
    /// Nobody used it before.
    First,
    /// By this very request, which came before. Its answer, when it got as far as one.
    Again(Option<Value>),
    /// By another request.
    Spent,
    /// Nobody did, and a later one for the task was used since: the task was changed in between.
    Outdated,
}

/// What a use of `manifest` would be, without using it up.
pub fn known_use(state_dir: &Path, manifest: &LaunchManifest) -> io::Result<Use> {
    changing(state_dir, || {
        let (used, _) = read_used(state_dir)?;
        Ok(judge(used, manifest))
    })
}

/// Use up the approval `manifest`, before anything is done with it. It is on the disk once this
/// returns, so neither a crash nor whoever sends it again gets a second use of it.
pub fn use_approval(state_dir: &Path, manifest: &LaunchManifest) -> io::Result<Use> {
    changing(state_dir, || {
        let (used, end) = read_used(state_dir)?;
        let judged = judge(used, manifest);
        if judged == Use::First {
            append(state_dir, end, manifest, None)?;
        }
        Ok(judged)
    })
}

fn judge(used: Vec<Used>, manifest: &LaunchManifest) -> Use {
    let mut same = None;
    let mut outdated = false;
    for line in used {
        let known = &line.manifest;
        let approval = known.approval_id == manifest.approval_id;
        let operation = known.operation_id == manifest.operation_id;
        match (approval, operation) {
            (false, false) => {
                let same_task = (known.task_id, known.board_generation)
                    == (manifest.task_id, manifest.board_generation);
                outdated |= same_task && known.execution_generation > manifest.execution_generation;
            }
            (true, true) if known == manifest => same = Some(line.answer.or(same.flatten())),
            _ => return Use::Spent,
        }
    }
    match same {
        Some(answer) => Use::Again(answer),
        None if outdated => Use::Outdated,
        None => Use::First,
    }
}

/// The approval that the request `operation` came with, when one ever did.
pub fn used_by(state_dir: &Path, operation: Uuid) -> io::Result<Option<LaunchManifest>> {
    changing(state_dir, || {
        let (used, _) = read_used(state_dir)?;
        let mut used = used.into_iter().map(|line| line.manifest);
        Ok(used.find(|manifest| manifest.operation_id == operation))
    })
}

/// Note what came of `manifest`, which was used up before. A `null` would read as nothing. The first
/// answer stands, so the file grows by no more than one for each approval.
pub fn note_answer(state_dir: &Path, manifest: &LaunchManifest, answer: &Value) -> io::Result<()> {
    changing(state_dir, || {
        let (used, end) = read_used(state_dir)?;
        let mut answered = used.iter().filter(|line| line.answer.is_some());
        if answered.any(|line| line.manifest == *manifest) {
            return Ok(());
        }
        append(state_dir, end, manifest, Some(answer.clone()))
    })
}

/// Every line, and where the last whole one ends. A half line is of a use that was never told to
/// have been noted, so nothing was done with it. Any other that does not read is an error: it may
/// be an approval that is used up.
fn read_used(state_dir: &Path) -> io::Result<(Vec<Used>, u64)> {
    let path = state_dir.join(APPROVALS_FILE);
    let content = match fs::read(&path) {
        Ok(content) => content,
        Err(error) if error.kind() == io::ErrorKind::NotFound => return Ok((Vec::new(), 0)),
        Err(error) => return Err(error),
    };
    let end = content.iter().rposition(|byte| *byte == b'\n');
    let whole = &content[..end.map_or(0, |at| at + 1)];
    let lines = whole.split_inclusive(|byte| *byte == b'\n').enumerate();
    let used = lines.map(|(at, line)| {
        serde_json::from_slice(line).map_err(|_| {
            io::Error::other(format!("{APPROVALS_FILE} is malformed at line {}", at + 1))
        })
    });
    Ok((used.collect::<io::Result<_>>()?, whole.len() as u64))
}

fn append(
    state_dir: &Path,
    end: u64,
    manifest: &LaunchManifest,
    answer: Option<Value>,
) -> io::Result<()> {
    let path = state_dir.join(APPROVALS_FILE);
    if !path.try_exists()? {
        write_secret_file(state_dir, APPROVALS_FILE, "")?;
    }
    let mut file = fs::OpenOptions::new().write(true).open(&path)?;
    file.set_len(end)?;
    file.seek(SeekFrom::Start(end))?;
    let mut line = serde_json::to_vec(&Used {
        manifest: manifest.clone(),
        answer,
    })?;
    line.push(b'\n');
    file.write_all(&line)?;
    crate::fsperm::sync_file(&file)
}

/// A dispatch that this machine launched. Home names it by its request only.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Run {
    pub operation_id: Uuid,
    pub task_id: Uuid,
    pub number: u64,
    pub title: String,
    pub project_id: String,
    pub project: PathBuf,
    pub profile_name: String,
    pub record: Dispatch,
    /// Its launcher was about to run, so an agent may have worked in its worktree. Never taken back:
    /// it holds when the agent is gone, and everything else that told of it. One that does not say
    /// is taken for launched.
    #[serde(default = "launched")]
    pub launched: bool,
    /// The board has it on record.
    #[serde(default)]
    pub acknowledged: bool,
}

fn launched() -> bool {
    true
}

impl Run {
    /// Whether it is the owner's alone to remove.
    pub fn is_kept(&self) -> bool {
        self.launched || self.acknowledged
    }

    /// Whether `other` is the same dispatch in the same place. The board's word that it has it on
    /// record may come at any time, and changes nothing about that.
    pub fn is_still(&self, other: &Self) -> bool {
        let acknowledged = self.acknowledged;
        let other = Self {
            acknowledged,
            ..other.clone()
        };
        *self == other
    }
}

#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct Runs {
    version: u32,
    runs: Vec<Run>,
}

fn read_runs(state_dir: &Path) -> io::Result<Vec<Run>> {
    let runs: Option<Runs> = read(state_dir, RUNS_FILE)?;
    let Some(runs) = runs else {
        return Ok(Vec::new());
    };
    check_version(RUNS_FILE, runs.version)?;
    Ok(runs.runs)
}

/// The dispatch that the request `operation` made here.
pub fn run_of(state_dir: &Path, operation: Uuid) -> io::Result<Option<Run>> {
    let mut runs = read_runs(state_dir)?.into_iter();
    Ok(runs.find(|run| run.operation_id == operation))
}

/// Keep `run`, in place of what is known of the same request. That it was launched or acknowledged
/// stays known.
pub fn keep_run(state_dir: &Path, mut run: Run) -> io::Result<()> {
    change_runs(state_dir, |runs| {
        runs.retain(|known| {
            let same = known.operation_id == run.operation_id;
            run.launched |= same && known.launched;
            run.acknowledged |= same && known.acknowledged;
            !same
        });
        runs.push(run);
    })
}

/// The board has the dispatch of `operation` on record.
pub fn acknowledge_run(state_dir: &Path, operation: Uuid) -> io::Result<()> {
    change_runs(state_dir, |runs| {
        for run in runs.iter_mut().filter(|run| run.operation_id == operation) {
            run.acknowledged = true;
        }
    })
}

/// Forget the dispatch of `operation`, which was taken back. One that is kept stays.
pub fn forget_run(state_dir: &Path, operation: Uuid) -> io::Result<()> {
    change_runs(state_dir, |runs| {
        runs.retain(|known| known.operation_id != operation || known.is_kept());
    })
}

fn change_runs(state_dir: &Path, change: impl FnOnce(&mut Vec<Run>)) -> io::Result<()> {
    changing(state_dir, || {
        let mut runs = read_runs(state_dir)?;
        change(&mut runs);
        let version = VERSION;
        write(state_dir, RUNS_FILE, &Runs { version, runs })
    })
}

/// On Home: how another process of the owner's gets to a runner that is connected to this one.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct RunnerDoor {
    pub version: u32,
    /// Which connection of the runner it leads to. A later one has a higher number.
    pub link: u64,
    /// On loopback.
    pub port: u16,
    pub secret: Secret,
}

impl RunnerDoor {
    pub const VERSION: u32 = VERSION;

    fn file(device: Uuid) -> String {
        format!("{DOOR_PREFIX}{}.json", device.simple())
    }

    pub fn read(state_dir: &Path, device: Uuid) -> io::Result<Option<Self>> {
        let name = Self::file(device);
        let door: Option<Self> = read(state_dir, &name)?;
        if let Some(door) = &door {
            check_version(&name, door.version)?;
        }
        Ok(door)
    }

    /// Put this one up, unless one to a later connection is there. False then.
    pub fn open(&self, state_dir: &Path, device: Uuid) -> io::Result<bool> {
        changing(state_dir, || {
            let there = Self::read(state_dir, device)?;
            if there.is_some_and(|there| there.link > self.link) {
                return Ok(false);
            }
            write(state_dir, &Self::file(device), self)?;
            Ok(true)
        })
    }

    /// Take this one away, and no other that is there by now.
    pub fn close(&self, state_dir: &Path, device: Uuid) -> io::Result<()> {
        changing(state_dir, || {
            if Self::read(state_dir, device)?.as_ref() == Some(self) {
                fs::remove_file(state_dir.join(Self::file(device)))?;
            }
            Ok(())
        })
    }
}

#[cfg(test)]
pub(crate) mod tests {
    use std::sync::atomic::{AtomicU32, Ordering};

    use serde_json::json;

    use super::*;
    use crate::signing::tests::{every_action, manifest};

    pub(crate) struct TempDir(pub(crate) PathBuf);

    impl TempDir {
        pub(crate) fn new(name: &str) -> Self {
            static SEQ: AtomicU32 = AtomicU32::new(0);
            let seq = SEQ.fetch_add(1, Ordering::Relaxed);
            let name = format!("tsk-runner-{name}-{}-{seq}", std::process::id());
            let path = std::env::temp_dir().join(name);
            let _ = fs::remove_dir_all(&path);
            fs::create_dir_all(&path).expect("directory");
            Self(path)
        }
    }

    impl Drop for TempDir {
        fn drop(&mut self) {
            let _ = fs::remove_dir_all(&self.0);
        }
    }

    #[test]
    fn an_approval_is_used_once_by_one_request() {
        let dir = TempDir::new("used");
        for action in every_action() {
            let approved = manifest(action);
            let use_it = |manifest: &LaunchManifest| use_approval(&dir.0, manifest).expect("use");
            assert_eq!(use_it(&approved), Use::First);
            assert_eq!(
                use_it(&approved),
                Use::Again(None),
                "cut off before its answer"
            );
            note_answer(&dir.0, &approved, &json!("sent")).expect("note");
            assert_eq!(use_it(&approved), Use::Again(Some(json!("sent"))));

            let mut other = approved.clone();
            other.operation_id = Uuid::new_v4();
            assert_eq!(use_it(&other), Use::Spent, "another request with it");
            let mut other = approved.clone();
            other.approval_id = Uuid::new_v4();
            assert_eq!(
                use_it(&other),
                Use::Spent,
                "another approval for the request"
            );
            let mut other = approved;
            other.number += 1;
            assert_eq!(use_it(&other), Use::Spent, "other words under the same ids");
        }
    }

    #[test]
    fn an_approval_from_before_a_later_one_is_out_of_date() {
        let dir = TempDir::new("outdated");
        let approved = manifest(every_action()[0].clone());
        let mut later = approved.clone();
        (later.approval_id, later.operation_id) = (Uuid::new_v4(), Uuid::new_v4());
        later.execution_generation += 1;
        assert_eq!(known_use(&dir.0, &later).expect("look"), Use::First);
        assert_eq!(use_approval(&dir.0, &later).expect("use"), Use::First);
        for look in [known_use, use_approval] {
            assert_eq!(look(&dir.0, &approved).expect("late"), Use::Outdated);
        }
        let mut other_task = approved.clone();
        other_task.task_id = Uuid::new_v4();
        assert_eq!(use_approval(&dir.0, &other_task).expect("use"), Use::First);
        let used =
            |manifest: &LaunchManifest| used_by(&dir.0, manifest.operation_id).expect("read");
        assert_eq!(used(&later), Some(later.clone()));
        let mut never = approved;
        never.operation_id = Uuid::new_v4();
        assert_eq!(used(&never), None);
    }

    #[test]
    fn many_at_once_get_one_use() {
        let dir = TempDir::new("race");
        let approved = manifest(every_action()[0].clone());
        let first = std::thread::scope(|scope| {
            let tries: Vec<_> = (0..8)
                .map(|_| scope.spawn(|| use_approval(&dir.0, &approved).expect("use")))
                .collect();
            let uses = tries.into_iter().map(|one| one.join().expect("join"));
            uses.filter(|used| *used == Use::First).count()
        });
        assert_eq!(first, 1);
    }

    /// Half a line was never acted on. A whole one that does not read may be a used approval.
    #[test]
    fn a_damaged_journal_gives_nothing_back() {
        let dir = TempDir::new("damaged");
        let [one, two] = [0, 1].map(|at| manifest(every_action()[at].clone()));
        assert_eq!(use_approval(&dir.0, &one).expect("use"), Use::First);
        let path = dir.0.join(APPROVALS_FILE);
        let whole = fs::read(&path).expect("journal");
        fs::write(&path, [&whole[..], b"{\"manifest\":{\"v"].concat()).expect("tear");
        assert_eq!(use_approval(&dir.0, &two).expect("use"), Use::First);
        for used in [&one, &two] {
            assert_eq!(use_approval(&dir.0, used).expect("use"), Use::Again(None));
        }
        fs::write(&path, [b"nonsense\n", &whole[..]].concat()).expect("damage");
        assert!(use_approval(&dir.0, &one).is_err());
        assert!(use_approval(&dir.0, &manifest(every_action()[2].clone())).is_err());
    }

    #[test]
    fn a_door_to_an_earlier_connection_takes_no_place() {
        let dir = TempDir::new("door");
        let device = Uuid::new_v4();
        let door = |link| RunnerDoor {
            version: RunnerDoor::VERSION,
            link,
            port: 7,
            secret: Secret::new([link as u8; 32]),
        };
        assert!(door(2).open(&dir.0, device).expect("open"));
        assert!(!door(1).open(&dir.0, device).expect("too late"));
        door(1).close(&dir.0, device).expect("not its own");
        let there = |device| RunnerDoor::read(&dir.0, device).expect("read");
        assert_eq!(there(device), Some(door(2)));
        assert_eq!(there(Uuid::new_v4()), None);
        door(2).close(&dir.0, device).expect("close");
        assert_eq!(there(device), None);
    }

    /// Every file with a secret, or that decides what is done here, made by what makes it, with
    /// `mark` in each: the owner's key, and what a runner and its Home keep. Gives their names.
    pub(crate) fn every_private_file(state_dir: &Path, mark: &str) -> Vec<String> {
        crate::signing::OwnerKey::read_or_make(state_dir).expect("key");
        let mut approved = manifest(every_action()[0].clone());
        approved.project_id = mark.into();
        use_approval(state_dir, &approved).expect("use");
        note_answer(state_dir, &approved, &json!(mark)).expect("note");
        let place = |trust: &mut Trust| trust.projects.insert(mark.into(), "/src/app".into());
        Trust::change(state_dir, place).expect("trust");
        let record = json!({
            "argv": [], "worktree": "/src/tree", "branch": "tsk/t12", "session": "w1",
            "at": [1, 0], "host": "herdr", "cleaned": false,
        });
        let run = Run {
            operation_id: approved.operation_id,
            task_id: approved.task_id,
            number: 12,
            title: mark.into(),
            project_id: mark.into(),
            project: "/src/app".into(),
            profile_name: "claude".into(),
            record: serde_json::from_value(record).expect("record"),
            launched: false,
            acknowledged: false,
        };
        keep_run(state_dir, run).expect("run");
        let token = Secret::new([0xb7; 32]);
        let runner = RunnerCredentials {
            version: RunnerCredentials::VERSION,
            home_id: EnvId::parse("home-1").expect("id"),
            board_generation: Uuid::nil(),
            device_id: Uuid::nil(),
            token: token.clone(),
        };
        write_runner(state_dir, &runner).expect("credential");
        assert_eq!(read_runner(state_dir).expect("read"), Some(runner));
        let device = Uuid::new_v4();
        let door = RunnerDoor {
            version: RunnerDoor::VERSION,
            link: 1,
            port: 7,
            secret: token,
        };
        assert!(door.open(state_dir, device).expect("door"));
        [
            crate::signing::OWNER_KEY_FILE,
            RUNNER_FILE,
            TRUST_FILE,
            APPROVALS_FILE,
            RUNS_FILE,
            &format!("{DOOR_PREFIX}{}.json", device.simple()),
        ]
        .map(str::to_string)
        .into()
    }

    /// Whoever asks over and over what became of a request makes nothing grow.
    #[test]
    fn an_approval_has_one_answer() {
        let dir = TempDir::new("one-answer");
        let approved = manifest(every_action()[0].clone());
        use_approval(&dir.0, &approved).expect("use");
        note_answer(&dir.0, &approved, &json!("over")).expect("note");
        let size = || {
            fs::metadata(dir.0.join(APPROVALS_FILE))
                .expect("file")
                .len()
        };
        let first = size();
        for answer in ["over", "sent"] {
            note_answer(&dir.0, &approved, &json!(answer)).expect("note");
        }
        assert_eq!(size(), first);
        let used = use_approval(&dir.0, &approved).expect("use");
        assert_eq!(used, Use::Again(Some(json!("over"))));
    }

    /// What was launched, or is on the board, stays that whatever is noted of it later.
    #[test]
    fn a_dispatch_that_was_launched_is_not_forgotten() {
        let dir = TempDir::new("kept");
        every_private_file(&dir.0, "app");
        let operation = read_runs(&dir.0).expect("read")[0].operation_id;
        let there = || run_of(&dir.0, operation).expect("read");
        let known = there().expect("kept");
        assert!(!known.is_kept());
        let file = dir.0.join(RUNS_FILE);
        let written = fs::read_to_string(&file).expect("file");

        for acknowledged in [false, true] {
            fs::write(&file, &written).expect("file");
            match acknowledged {
                true => acknowledge_run(&dir.0, operation).expect("note"),
                false => {
                    let launched = true;
                    let run = Run {
                        launched,
                        ..known.clone()
                    };
                    keep_run(&dir.0, run).expect("note");
                }
            }
            keep_run(&dir.0, known.clone()).expect("note");
            forget_run(&dir.0, operation).expect("forget");
            let run = there().expect("still there");
            assert_eq!(
                (run.launched, run.acknowledged),
                (!acknowledged, acknowledged)
            );
        }

        // One from before that was noted may have been launched.
        let mut old: Value = serde_json::from_str(&written).expect("json");
        let run = old["runs"][0].as_object_mut().expect("a dispatch");
        run.remove("launched");
        run.remove("acknowledged");
        fs::write(&file, old.to_string()).expect("file");
        assert!(there().expect("read").is_kept());

        fs::write(&file, &written).expect("file");
        forget_run(&dir.0, operation).expect("forget");
        assert_eq!(there(), None);
    }

    #[cfg(unix)]
    #[test]
    fn nobody_else_can_read_what_a_runner_keeps() {
        use std::os::unix::fs::PermissionsExt;
        let dir = TempDir::new("modes");
        let files = every_private_file(&dir.0, "app");
        let mode = |name: &str| {
            let file = fs::metadata(dir.0.join(name)).expect("file");
            file.permissions().mode() & 0o777
        };
        for name in &files {
            assert_eq!(mode(name), 0o600, "{name}");
        }
        // Nor is there anything beside them, as what a write goes through would be.
        for entry in fs::read_dir(&dir.0).expect("directory").flatten() {
            let name = entry.file_name().to_string_lossy().into_owned();
            let is_known =
                is_private_state_name(&name) || crate::signing::is_private_state_name(&name);
            assert!(is_known, "{name}");
            assert!(files.contains(&name) || name.ends_with(".lock"), "{name}");
            assert_eq!(mode(&name), 0o600, "{name}");
        }
    }

    #[cfg(windows)]
    #[test]
    fn nobody_else_can_read_what_a_runner_keeps() {
        let dir = TempDir::new("access");
        for name in every_private_file(&dir.0, "app") {
            let who = crate::fsperm::owner_only::who_may_open(&dir.0.join(&name));
            // Nothing from the directory, owned by this user, and this user alone is let in.
            assert_eq!(
                who.expect("access list"),
                (true, true, vec![true]),
                "{name}"
            );
        }
    }
}
