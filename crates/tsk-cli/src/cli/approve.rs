//! `tsk approve`: the owner's signature on what an agent on another machine may do. It is made with
//! the key in this machine's state directory, on Home or on a device of the owner's.

use std::io::{Read, Write};
use std::path::{Path, PathBuf};

use crate::agents::MergeMethod;
use crate::cli::args::ArgCursor;
use crate::cli::common;
use crate::cli::context::InvocationContext;
use crate::cli::parser::{parse_task_address, TaskAddress};
use crate::cli::runner::what_is_approved;
use crate::cli::status::launch_released_after_done;
use crate::dispatch::exec::{home_router, way_of};
use crate::dispatch::{self, Released};
use crate::domain::{
    ApprovedAction, Brief, DomainState, EnvId, LaunchManifest, TargetEnv, Task, TaskScope, OWNER,
};
use crate::signing::{OwnerKey, OwnerPublicKey};
use crate::text::terminal_text;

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
    /// `--yes`: sign what is shown without asking.
    pub yes: bool,
    pub state_dir: Option<PathBuf>,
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
            "--yes" | "-y" => parsed.yes = true,
            "--help" => parsed.help = true,
            flag if flag.starts_with('-') => {
                return Err(format!("unknown approve argument {flag}"));
            }
            task => {
                if parsed.task.replace(parse_task_address(task)?).is_some() {
                    return Err("approve takes one task".into());
                }
            }
        }
        cursor.advance();
    }
    if parsed.help {
        return Ok(parsed);
    }
    if parsed.key {
        if parsed.task.is_some() || !what.is_empty() || !values.is_empty() || parsed.yes {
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

fn is_the_owner(context: &InvocationContext) -> Result<(), ApproveError> {
    match context.actor == OWNER {
        true => Ok(()),
        false => Err(refused(
            "owner-only",
            "an approval is the owner's own word, and no agent gives it",
        )),
    }
}

/// Show `text` and take the answer from `stdin`, where only a yes is one.
pub fn ask(text: &str, yes: bool, stdin: &mut impl Read) -> Result<(), ApproveError> {
    let show = |text: &str| {
        let mut shown = std::io::stderr().lock();
        shown
            .write_all(text.as_bytes())
            .and_then(|()| shown.flush())
    };
    let shown = match yes {
        true => show(&format!("{text}\n")),
        false => show(&format!("{text}\nSign it? [y/N] ")),
    };
    // Nobody signs what they could not read.
    shown.map_err(|error| refused("not-confirmed", format!("could not show it: {error}")))?;
    if yes {
        return Ok(());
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
            "nobody is here to say yes; read what is shown and pass --yes",
        )),
        _ => Err(refused("not-confirmed", "nothing was signed")),
    }
}

/// The public key to give to a runner. Makes a key when there is none.
pub fn key(
    state_dir: Option<PathBuf>,
    context: &InvocationContext,
) -> Result<OwnerPublicKey, ApproveError> {
    is_the_owner(context)?;
    let key = OwnerKey::read_or_make(&context.state_dir(state_dir));
    let key = key.map_err(|error| ApproveError::Store(error.to_string()))?;
    Ok(key.public())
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

/// Shows a person what they are about to sign, and says why not when they do not agree.
pub type Agrees<'a> = &'a mut dyn FnMut(&str) -> Result<(), ApproveError>;

/// Approve `what` for the task as it was looked at. A task that waited for this alone starts.
///
/// On a device it is Home that says what the task is, and Home may be in someone else's hands. So
/// there the owner reads all of it before it is signed (`agrees`).
pub fn run(
    target: TaskAddress,
    what: &What,
    state_dir: Option<PathBuf>,
    context: &InvocationContext,
    agrees: Agrees<'_>,
) -> Result<Approved, ApproveError> {
    is_the_owner(context)?;
    let state_dir = context.state_dir(state_dir);
    let store = context.store(Some(state_dir.clone()));
    // Whoever takes an approval back signs nothing.
    let key = match what {
        What::Withdraw => None,
        _ => Some(owner_key(&state_dir)?),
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
    let home = context.home().filter(|home| !home.is_offline());
    if let (Some(home), Some((draft, _))) = (home, &to_sign) {
        agrees(&draft.shown(&board))?;
        // They may have taken their time.
        home.refresh()
            .map_err(|failure| ApproveError::Store(home.fail(failure)))?;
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

fn owner_key(state_dir: &Path) -> Result<OwnerKey, ApproveError> {
    let key = OwnerKey::read(state_dir);
    let key = key.map_err(|error| ApproveError::Store(error.to_string()))?;
    key.ok_or_else(no_key)
}

fn no_key() -> ApproveError {
    refused(
        "no-key",
        "you have no key on this machine; tsk approve --key makes one, for tsk runner trust on each runner",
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
    /// stands beside what the approval names them by.
    fn shown(&self, board: &DomainState) -> String {
        let manifest = &self.manifest;
        let project = &manifest.project_id;
        let mut lines = vec![format!("This is what you sign for {}:", self.name)];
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
        format!("{}\n{}", lines.join("\n"), what_is_approved(manifest))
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
        assert!(!parse(&args("T5")).expect("asks").yes);
        for yes in ["T5 --yes", "-y T5 --clean"] {
            assert!(parse(&args(yes)).expect(yes).yes, "{yes}");
        }
        for wrong in [
            "",
            "T5 T6",
            "T5 --again --clean",
            "T5 --key",
            "--key --yes",
            "T5 --pr 42",
            "T5 --merge",
            "T5 --merge --pr 42",
            "T5 --merge --pr 42 --head ab12",
            "T5 --force",
        ] {
            assert!(parse(&args(wrong)).is_err(), "{wrong}");
        }
    }

    /// Only a yes is one, and whoever is not there gave none.
    #[test]
    fn nothing_is_signed_without_a_yes() {
        let answer = |yes: bool, typed: &str| match ask("the text", yes, &mut typed.as_bytes()) {
            Ok(()) => "signed",
            Err(ApproveError::Refused { code, .. }) => code,
            Err(ApproveError::Store(error)) => panic!("{error}"),
        };
        for typed in ["y\n", " YES \r\n", "y"] {
            assert_eq!(answer(false, typed), "signed", "{typed:?}");
        }
        for typed in ["n\n", "\n", "yep\n", "no\ny\n", &"y".repeat(200)] {
            assert_eq!(answer(false, typed), "not-confirmed", "{typed:?}");
        }
        assert_eq!(answer(false, ""), "needs-terminal");
        assert_eq!(answer(true, "n\n"), "signed");
        let mut typed = "n\ny\n".as_bytes();
        assert!(ask("one", false, &mut typed).is_err());
        assert_eq!(ask("another", false, &mut typed), Ok(()), "a line each");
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
            &mut |_| Ok(()),
        );
        assert!(owner_only(refused.expect_err("approval")));
        assert!(!dir.exists(), "no key was made either");
    }
}
