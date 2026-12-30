//! `tsk approve`: the owner's signature on what an agent on another machine may do. It is made with
//! the key in this machine's state directory, on Home or on a device of the owner's.

use std::io::{Read, Write};
use std::path::{Path, PathBuf};

use crate::agents::MergeMethod;
use crate::cli::args::ArgCursor;
use crate::cli::common;
use crate::cli::context::InvocationContext;
use crate::cli::home::offline::copy_of;
use crate::cli::home::words::HomeWords;
use crate::cli::home::HomeSession;
use crate::cli::parser::TaskAddress;
use crate::cli::runner::what_is_approved;
use crate::cli::status::launch_released_after_done;
use crate::device::Role;
use crate::dispatch::exec::{home_router, way_of};
use crate::dispatch::{self, Released};
use crate::domain::{
    ApprovedAction, Brief, DomainState, EnvId, LaunchManifest, TargetEnv, Task, TaskScope, OWNER,
};
use crate::homes::{HomeName, ResolvedHome};
use crate::signing::{digest_of, OwnerKey, OwnerPublicKey};
use crate::text::terminal_text;
use uuid::Uuid;

/// No answer is longer.
const ANSWER_MAX: usize = 64;

/// What is approved.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub enum What {
    #[default]
    Launch,
    Again,
    Clean,
    Merge {
        pr: u64,
        head: String,
        method: MergeMethod,
    },
    /// Nothing any more: take back what was approved and not used.
    Withdraw,
}

/// Parsed `tsk approve` input.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct FlagApprove {
    pub task: Option<TaskAddress>,
    pub what: What,
    /// `--key`: print the public key, and make one if there is none.
    pub key: bool,
    /// `--confirm`: the digest of what the owner read before.
    pub confirm: Option<String>,
    pub state_dir: Option<PathBuf>,
    /// Which Home it is for, as far as it says.
    pub homes: HomeWords,
    pub help: bool,
}

/// Parse `tsk approve` arguments, including argv0.
pub fn parse(args: &[String]) -> Result<FlagApprove, String> {
    let mut cursor = ArgCursor::for_verb(args, "approve")?;
    let mut parsed = FlagApprove::default();
    let mut what: Vec<&str> = Vec::new();
    let mut values: Vec<(&str, String)> = Vec::new();
    'next: while let Some(word) = cursor.peek() {
        if let Some(dir) = cursor.take_state_dir()? {
            parsed.state_dir = Some(dir);
            continue;
        }
        if cursor.take_home()? {
            continue;
        }
        if let Some(digest) = cursor.take_value_flag("--confirm")? {
            if digest.len() != 64 || !digest.bytes().all(|byte| byte.is_ascii_hexdigit()) {
                return Err("--confirm takes the digest that approve showed, all 64 digits".into());
            }
            if parsed.confirm.replace(digest).is_some() {
                return Err("--confirm given more than once".into());
            }
            continue;
        }
        for name in ["--pr", "--head", "--method"] {
            if let Some(value) = cursor.take_value_flag(name)? {
                if values.iter().any(|(known, _)| *known == name) {
                    return Err(format!("{name} given more than once"));
                }
                values.push((name, value));
                continue 'next;
            }
        }
        match word {
            "--again" | "--clean" | "--merge" | "--withdraw" => what.push(word),
            "--key" => parsed.key = true,
            "--help" => parsed.help = true,
            flag if flag.starts_with('-') => {
                return Err(format!("unknown approve argument {flag}"));
            }
            task => {
                if parsed.task.replace(cursor.task(task)?).is_some() {
                    return Err("approve takes one task".into());
                }
            }
        }
        cursor.advance();
    }
    parsed.homes = cursor.homes;
    if parsed.help {
        return Ok(parsed);
    }
    if parsed.key {
        if parsed.task.is_some()
            || !what.is_empty()
            || !values.is_empty()
            || parsed.confirm.is_some()
        {
            return Err("--key goes with nothing else".into());
        }
        return Ok(parsed);
    }
    if parsed.task.is_none() {
        return Err("task number is required".into());
    }
    if let [one, other, ..] = what.as_slice() {
        return Err(format!("{one} and {other} cannot be combined"));
    }
    if what == ["--withdraw"] && parsed.confirm.is_some() {
        return Err("--withdraw signs nothing, so there is nothing to --confirm".into());
    }
    let merges = what == ["--merge"];
    if let Some((flag, _)) = values.first().filter(|_| !merges) {
        return Err(format!("{flag} goes with --merge"));
    }
    let value = |name: &str| {
        let found = values.iter().find(|(known, _)| *known == name);
        found.map(|(_, value)| value.as_str())
    };
    parsed.what = match what.first() {
        None => What::Launch,
        Some(&"--again") => What::Again,
        Some(&"--clean") => What::Clean,
        Some(&"--withdraw") => What::Withdraw,
        Some(_) => What::Merge {
            pr: value("--pr")
                .and_then(|pr| pr.trim_start_matches('#').parse().ok())
                .ok_or("--merge needs --pr <number>")?,
            head: value("--head")
                .filter(|head| is_commit(head))
                .ok_or("--merge needs --head <commit>, all of it: the pull request is merged at that commit only")?
                .to_lowercase(),
            method: match value("--method") {
                None | Some("merge") => MergeMethod::Merge,
                Some("squash") => MergeMethod::Squash,
                Some("rebase") => MergeMethod::Rebase,
                Some(_) => return Err("--method takes merge, squash or rebase".into()),
            },
        },
    };
    Ok(parsed)
}

fn is_commit(text: &str) -> bool {
    [40, 64].contains(&text.len()) && text.bytes().all(|byte| byte.is_ascii_hexdigit())
}

/// Why nothing was approved.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ApproveError {
    Refused { code: &'static str, message: String },
    Store(String),
}

impl ApproveError {
    pub fn message(&self) -> &str {
        match self {
            Self::Refused { message, .. } | Self::Store(message) => message,
        }
    }
}

fn refused(code: &'static str, message: impl Into<String>) -> ApproveError {
    ApproveError::Refused {
        code,
        message: message.into(),
    }
}

fn is_the_owner(actor: &str) -> Result<(), ApproveError> {
    match actor == OWNER {
        true => Ok(()),
        false => Err(refused(
            "owner-only",
            "an approval is the owner's own word, and no agent gives it",
        )),
    }
}

/// What the owner reads before they sign it, and what stands for all of it.
struct Shown {
    text: String,
    /// SHA-256, in hex and all of it: whoever writes the text could find two that agree in a part.
    digest: String,
}

/// Show what is to be signed, and see that the owner agrees to that: by a yes on `stdin`, or by the
/// digest of it that they were shown before (`confirm`), which is no yes to anything else.
fn ask(shown: &Shown, confirm: Option<&str>, stdin: &mut dyn Read) -> Result<(), ApproveError> {
    let Shown { text, digest } = shown;
    let question = match confirm {
        Some(_) => "",
        None => "Sign it? [y/N] ",
    };
    let mut stderr = std::io::stderr().lock();
    write!(stderr, "{text}\nDigest: {digest}\n{question}")
        .and_then(|()| stderr.flush())
        // Nobody signs what they could not read.
        .map_err(|error| refused("not-confirmed", format!("could not show it: {error}")))?;
    drop(stderr);
    if let Some(confirmed) = confirm {
        return match confirmed.eq_ignore_ascii_case(digest) {
            true => Ok(()),
            false => Err(refused(
                "task-changed",
                "that digest is of something else; nothing was signed, so read what is shown now",
            )),
        };
    }
    // One byte at a time: what follows is for whoever reads next.
    let (mut typed, mut byte) = (Vec::new(), [0]);
    while typed.len() < ANSWER_MAX && matches!(stdin.read(&mut byte), Ok(1)) && byte != *b"\n" {
        typed.push(byte[0]);
    }
    let typed = String::from_utf8_lossy(&typed).trim().to_lowercase();
    match typed.as_str() {
        "y" | "yes" => Ok(()),
        "" if byte != *b"\n" => Err(refused(
            "needs-terminal",
            format!("nobody is here to say yes; read what is shown and run again with --confirm {digest}"),
        )),
        _ => Err(refused("not-confirmed", "nothing was signed")),
    }
}

/// The public key to give to a runner. Makes a key when there is none.
pub fn key(
    state_dir: Option<PathBuf>,
    context: &InvocationContext,
) -> Result<OwnerPublicKey, ApproveError> {
    is_the_owner(&context.actor)?;
    let key = context.make_owner_key(state_dir);
    let key = key.map_err(|error| ApproveError::Store(error.to_string()))?;
    // What is printed is the key alone, and says of no Home. A runner trusts it for one.
    if let Some((home, called)) = context.home().and_then(|home| Some((home, home.called()?))) {
        home.note_once(format!("this is your key for the Home {called}"));
    }
    Ok(key.public())
}

/// What this machine alone can say against the approval that `args` ask for, before the Home it is
/// for hears of it: an agent asks, or the owner has no key for that Home here.
pub(crate) fn check_here(
    args: &[String],
    home: &ResolvedHome,
    actor: &str,
) -> Result<(), ApproveError> {
    // A mistake in the words is told by the verb itself.
    let Ok(input) = parse(args) else {
        return Ok(());
    };
    is_the_owner(actor)?;
    if input.task.is_none() {
        return Ok(());
    }
    if input.what != What::Withdraw {
        let key = OwnerKey::read(&home.home_dir);
        let key = key.map_err(|error| ApproveError::Store(error.to_string()))?;
        key.ok_or_else(|| no_key(home.name.as_ref()))?;
    }
    // A device has one role for as long as it is paired, so the kept copy is right about it. With
    // none the Home says so itself.
    let role = copy_of(home).ok().map(|board| board.you.role);
    if let Some(role) = role.filter(|role| *role < Role::Owner) {
        let why = format!(
            "this machine is a {} device, and only an owner one approves",
            role.key()
        );
        return Err(refused("role-refused", why));
    }
    Ok(())
}

/// What was approved, and what that started.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Approved {
    pub name: String,
    /// The action, in the words of a manifest. `None` when it was taken back.
    pub action: Option<&'static str>,
    pub machine: String,
    pub released: Vec<Released>,
}

/// Approve `what` for the task as it was looked at. A task that waited for this alone starts.
///
/// On a device it is Home that says what the task is, and Home may be in someone else's hands. So
/// there the owner reads all of it before it is signed, and agrees on `stdin` or with `confirm`.
pub fn run(
    target: TaskAddress,
    what: &What,
    state_dir: Option<PathBuf>,
    context: &InvocationContext,
    confirm: Option<&str>,
    stdin: &mut dyn Read,
) -> Result<Approved, ApproveError> {
    is_the_owner(&context.actor)?;
    let state_dir = context.state_dir(state_dir);
    let store = context.store(Some(state_dir.clone()));
    // Whoever takes an approval back signs nothing.
    let key = match what {
        What::Withdraw => None,
        _ => Some(owner_key(context, &state_dir)?),
    };
    let board = context.load(&store).map_err(ApproveError::Store)?;
    // Asked before the lock is taken: it fetches.
    let at = match (what, common::find_task(&board, target)) {
        (What::Launch, Some(task)) if context.home().is_none() => {
            base_commit(&board, task, &state_dir)
        }
        _ => None,
    };
    let to_sign = match key {
        None => None,
        Some(key) => Some((Draft::of(&board, target, what, at.clone())?, key)),
    };
    // Without Home nothing is approved at all, which the change itself says.
    let home = context.home();
    if let Some((draft, _)) = to_sign
        .as_ref()
        .filter(|_| home.is_none_or(|home| !home.is_offline()))
    {
        // Nobody is asked on Home. A digest that is given there still has to be the right one.
        if home.is_some() || confirm.is_some() {
            let named = home.map(|home| (home.title(), home.home_id()));
            ask(&draft.shown(&board, named), confirm, stdin)?;
        }
        if let Some(home) = home {
            // They may have taken their time.
            home.refresh()
                .map_err(|failure| ApproveError::Store(home.fail(failure)))?;
        }
    }
    let host_kind = context.host_kind();
    let actor = &context.actor;
    let is_home = context.home().is_none();
    let (approved, released, launches, token) = context
        .transition(&store, |state| {
            let (approved, changed) = match &to_sign {
                None => {
                    // Without one there is nothing to take back.
                    let had_one = common::find_task(state, target)
                        .is_some_and(|task| task.approval.is_some());
                    (withdraw(state, target), had_one)
                }
                Some((draft, key)) => {
                    let now = Draft::of(state, target, what, at.clone());
                    let signed =
                        now.and_then(|now| match now.manifest.says_the_same(&draft.manifest) {
                            true => draft.sign(state, key),
                            false => Err(refused(
                                "task-changed",
                                format!(
                                    "{} was changed meanwhile; look at it again",
                                    target.display()
                                ),
                            )),
                        });
                    (signed, true)
                }
            };
            let changed = approved.is_ok() && changed;
            // On a device Home does this itself, once it has the approval.
            let released = match changed && is_home {
                true => dispatch::plan_released(state, actor, host_kind, None),
                false => dispatch::PlannedRelease::default(),
            };
            let launches = dispatch::take_launches(state);
            let token = state.restore_token().map(str::to_owned);
            Ok(((approved, released, launches, token), changed))
        })
        .map_err(ApproveError::Store)?;
    let mut approved = approved?;
    let (_, mut host) = crate::cli::dispatch::system_host(Some(state_dir), context);
    approved.released = released.ask_host(host_kind, &mut host);
    if !launches.is_empty() {
        let token = token.as_deref();
        let launched = launch_released_after_done(&store, host_kind, &mut host, launches, token);
        let launched = launched.map_err(ApproveError::Store)?;
        approved.released.extend(launched);
    }
    Ok(approved)
}

fn owner_key(context: &InvocationContext, state_dir: &Path) -> Result<OwnerKey, ApproveError> {
    let key = context.owner_key(Some(state_dir.to_path_buf()));
    let key = key.map_err(|error| ApproveError::Store(error.to_string()))?;
    key.ok_or_else(|| no_key(context.home().and_then(HomeSession::called)))
}

/// A key of another Home may be here, and is none for the one that is `called` so.
fn no_key(called: Option<&HomeName>) -> ApproveError {
    let (for_it, flag) = called.map_or_else(Default::default, |home| {
        (format!(" for the Home {home}"), format!(" --home {home}"))
    });
    refused(
        "no-key",
        format!("you have no key{for_it} on this machine; tsk approve --key{flag} makes one, for tsk runner trust on each runner"),
    )
}

/// The commit that the base of `task` is at on its runner. `None` when the runner cannot say, and
/// for a task that waits: its base will have moved on by the time it starts.
fn base_commit(board: &DomainState, task: &Task, state_dir: &Path) -> Option<String> {
    if !board.waiting_on(task).is_empty() {
        return None;
    }
    let TargetEnv::Remote(env) = board.resolve_target_env(task) else {
        return None;
    };
    let TaskScope::Project { path } = &task.scope else {
        return None;
    };
    let router = home_router(state_dir, true);
    let at = router
        .remote(&env)
        .resolve_base(Path::new(path), task.base.as_deref());
    at.ok()?.commit
}

fn on_board(state: &DomainState, target: TaskAddress) -> Result<(&Task, String), ApproveError> {
    let task = common::find_task(state, target).filter(|task| !task.soft_deleted);
    let task = task.ok_or_else(|| {
        let name = target.display();
        refused("unknown-task", format!("{name} is not on the board"))
    })?;
    let name = task.name();
    let name = name.map_or_else(|| target.display(), |name| name.to_string());
    Ok((task, name))
}

/// Take back what was approved for the task. Nothing is saved.
fn withdraw(state: &mut DomainState, target: TaskAddress) -> Result<Approved, ApproveError> {
    let (task, name) = on_board(state, target)?;
    let id = task.id;
    let changed = state.set_approval(id, None);
    changed.map_err(|error| ApproveError::Store(error.to_string()))?;
    Ok(Approved {
        name,
        action: None,
        machine: String::new(),
        released: Vec::new(),
    })
}

/// What an approval would say, and is not signed yet.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Draft {
    pub manifest: LaunchManifest,
    name: String,
    machine: String,
}

impl Draft {
    /// The approval of `what` for the task as `state` has it.
    pub fn of(
        state: &DomainState,
        target: TaskAddress,
        what: &What,
        base_commit: Option<String>,
    ) -> Result<Self, ApproveError> {
        let (task, name) = on_board(state, target)?;
        let nothing = |why: &str| refused("nothing-to-approve", format!("{name}: {why}"));
        let dispatched = || {
            let run = task.dispatch.as_ref().and_then(|run| run.operation_id);
            run.ok_or_else(|| {
                refused(
                    "not-dispatched",
                    format!("{name} has no dispatch on another machine"),
                )
            })
        };
        let brief = || Brief::of(task);
        let action = match what {
            What::Withdraw => return Err(nothing("what is taken back is not signed")),
            What::Launch if task.dispatch.is_some() => {
                return Err(refused(
                    "already-dispatched",
                    format!("{name} was dispatched already; --again approves another launch"),
                ))
            }
            What::Launch => ApprovedAction::Launch {
                base: task.base.clone(),
                base_commit,
                brief: brief(),
            },
            What::Again => ApprovedAction::Relaunch {
                dispatch: dispatched()?,
                brief: brief(),
            },
            What::Clean => ApprovedAction::Clean {
                dispatch: dispatched()?,
            },
            What::Merge { pr, head, method } => ApprovedAction::MergePr {
                dispatch: dispatched()?,
                pr: *pr,
                head: head.clone(),
                way: way_of(*method),
            },
        };
        let manifest = state.manifest_to_keep(task.id, action);
        let manifest = manifest.map_err(nothing)?;
        let machine = EnvId::of_device(manifest.runner_device_id);
        let machine = state.environment_name(&machine).to_string();
        Ok(Self {
            manifest,
            name,
            machine,
        })
    }

    /// Whether `other` is about the same work: what an agent is told, and where it runs. How often
    /// the task moved on in between does not count.
    pub fn is_of_the_same_work(&self, other: &Self) -> bool {
        let other = LaunchManifest {
            execution_generation: self.manifest.execution_generation,
            ..other.manifest.clone()
        };
        self.manifest.says_the_same(&other)
    }

    /// Put it on its task in `state`, signed with `key`. Nothing is saved, nor started.
    pub fn sign(&self, state: &mut DomainState, key: &OwnerKey) -> Result<Approved, ApproveError> {
        let kept = state.set_approval(self.manifest.task_id, Some(key.sign(&self.manifest)));
        kept.map_err(|error| ApproveError::Store(error.to_string()))?;
        Ok(Approved {
            name: self.name.clone(),
            action: Some(self.manifest.action.name()),
            machine: self.machine.clone(),
            released: Vec::new(),
        })
    }

    /// All that is signed, for the owner to read. What `board` calls the project and the machine
    /// stands beside what the approval names them by. It begins with the `home` that
    /// it is for: what they call it, and the id that it proved as it let this machine in. The digest is of
    /// that too, so a yes to one Home is none to another with the same task.
    fn shown(&self, board: &DomainState, home: Option<(&str, &EnvId)>) -> Shown {
        let manifest = &self.manifest;
        let project = &manifest.project_id;
        let mut lines = vec![format!("This is what you sign for {}:", self.name)];
        if let Some((called, id)) = home {
            lines.push(format!("Home: {called} ({id})"));
        }
        lines.push(format!(
            "Machine: {} ({})",
            self.machine, manifest.runner_device_id
        ));
        if let Some(title) = board.project_title(project) {
            lines.push(format!("Project title: {title}"));
        }
        if let Some(dispatch) = manifest.action.dispatch() {
            lines.push(format!("Dispatch: {dispatch}"));
        }
        let lines: Vec<_> = lines.iter().map(|line| terminal_text(line)).collect();
        let text = format!("{}\n{}", lines.join("\n"), what_is_approved(manifest));
        // Its own ids are made anew each time that it is looked at.
        let said = LaunchManifest {
            approval_id: Uuid::nil(),
            operation_id: Uuid::nil(),
            ..manifest.clone()
        };
        let digest = digest_of(&format!("{}\n{text}", said.canonical()));
        Shown { text, digest }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn args(line: &str) -> Vec<String> {
        let words = ["tsk", "approve"]
            .into_iter()
            .chain(line.split_whitespace());
        words.map(str::to_string).collect()
    }

    #[test]
    fn one_thing_is_approved_at_a_time() {
        let head = "ab".repeat(20);
        let what = |line: &str| parse(&args(line)).expect(line).what;
        assert_eq!(what("T5"), What::Launch);
        assert_eq!(what("5 --again"), What::Again);
        assert_eq!(what("5 --clean"), What::Clean);
        assert_eq!(what("5 --withdraw"), What::Withdraw);
        let merge = |method| What::Merge {
            pr: 42,
            head: head.clone(),
            method,
        };
        let line = format!("5 --merge --pr 42 --head {head}");
        assert_eq!(what(&line), merge(MergeMethod::Merge));
        let squash = format!("{line} --method squash");
        assert_eq!(what(&squash), merge(MergeMethod::Squash));
        assert!(parse(&args("--key")).expect("key").key);
        assert_eq!(parse(&args("T5")).expect("asks").confirm, None);
        let digest = "0aF1".repeat(16);
        let confirms = parse(&args(&format!("T5 --clean --confirm {digest}")));
        assert_eq!(confirms.expect("a digest").confirm, Some(digest.clone()));
        for wrong in [
            "T5 --confirm".to_string(),
            "T5 --confirm=".to_string(),
            format!("T5 --confirm {}", &digest[1..]),
            format!("T5 --confirm {}g", &digest[1..]),
            format!("T5 --confirm {digest}0"),
            format!("T5 --confirm {digest} --confirm {digest}"),
            format!("T5 --withdraw --confirm {digest}"),
            format!("--key --confirm {digest}"),
        ] {
            assert!(parse(&args(&wrong)).is_err(), "{wrong}");
        }
        for wrong in [
            "",
            "T5 T6",
            "T5 --again --clean",
            "T5 --key",
            "T5 --yes",
            "T5 -y",
            "T5 --pr 42",
            "T5 --merge",
            "T5 --merge --pr 42",
            "T5 --merge --pr 42 --head ab12",
            "T5 --force",
        ] {
            assert!(parse(&args(wrong)).is_err(), "{wrong}");
        }
    }

    /// Only a yes is one, or the digest of this very text. Whoever is not there gave none.
    #[test]
    fn nothing_is_signed_without_a_yes() {
        let shown = Shown {
            text: "the text".into(),
            digest: "0a".repeat(32),
        };
        let answer = |confirm: Option<&str>, typed: &str| match ask(
            &shown,
            confirm,
            &mut typed.as_bytes(),
        ) {
            Ok(()) => "signed",
            Err(ApproveError::Refused { code, message }) => {
                let names_it = message.contains(&format!("--confirm {}", shown.digest));
                assert_eq!(names_it, code == "needs-terminal", "{message}");
                code
            }
            Err(ApproveError::Store(error)) => panic!("{error}"),
        };
        for typed in ["y\n", " YES \r\n", "y"] {
            assert_eq!(answer(None, typed), "signed", "{typed:?}");
        }
        for typed in ["n\n", "\n", "yep\n", "no\ny\n", &"y".repeat(200)] {
            assert_eq!(answer(None, typed), "not-confirmed", "{typed:?}");
        }
        assert_eq!(answer(None, ""), "needs-terminal");
        for digest in [shown.digest.clone(), shown.digest.to_uppercase()] {
            assert_eq!(answer(Some(&digest), ""), "signed");
        }
        // No yes makes up for a digest that is of something else, nor does a part of it.
        for digest in [&"0b".repeat(32), &shown.digest[..16], ""] {
            assert_eq!(answer(Some(digest), "y\n"), "task-changed", "{digest}");
        }
        let mut typed = "n\ny\n".as_bytes();
        assert!(ask(&shown, None, &mut typed).is_err());
        assert_eq!(ask(&shown, None, &mut typed), Ok(()), "a line each");
    }

    /// Two Homes may have the same task and be called the same, one after the other. A yes to the
    /// one is none to the other.
    #[test]
    fn the_digest_is_of_the_home_too() {
        let mut board = DomainState::new();
        let env = EnvId::of_device(Uuid::from_u128(1));
        board.register_environment(&env, "devbox").expect("join");
        let path = "/w/app".to_string();
        let task = board.create_assigned(
            "for an agent",
            None,
            TaskScope::Project { path },
            crate::domain::ProvenanceOrigin::Manual,
            None,
            Some("claude".into()),
        );
        let task = task.expect("a task");
        board.set_task_env(task, Some(env)).expect("sent there");
        board.assign_numbers_for_persistence();
        board.set_board_generation(Uuid::from_u128(2));
        let draft = Draft::of(&board, TaskAddress::Id(task), &What::Launch, None);
        let draft = draft.expect("a draft");
        let [one, other] = ["home-one", "home-two"].map(|id| EnvId::parse(id).expect("an id"));
        let shown = |home: &EnvId| draft.shown(&board, Some(("work", home)));
        for home in [&one, &other] {
            let line = format!("Home: work ({home})");
            let text = shown(home).text;
            assert!(text.lines().any(|it| it == line), "{line}: {text}");
        }
        assert_eq!(shown(&one).digest, shown(&one).digest);
        assert_ne!(shown(&one).digest, shown(&other).digest);
    }

    #[test]
    fn no_agent_approves_anything() {
        let dir = std::env::temp_dir().join(format!("tsk-approve-{}", uuid::Uuid::new_v4()));
        let context = InvocationContext::of("claude");
        let owner_only = |refused: ApproveError| matches!(refused, ApproveError::Refused { code, .. } if code == "owner-only");
        assert!(owner_only(
            key(Some(dir.clone()), &context).expect_err("key")
        ));
        let target = TaskAddress::Number(1);
        let refused = run(
            target,
            &What::Launch,
            Some(dir.clone()),
            &context,
            None,
            &mut std::io::empty(),
        );
        assert!(owner_only(refused.expect_err("approval")));
        assert!(!dir.exists(), "no key was made either");
    }
}
