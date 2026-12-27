//! `tsk approve`: the owner's signature on what an agent on another machine may do. It is made with
//! the key in this machine's state directory, on Home or on a device of the owner's.

use std::path::{Path, PathBuf};

use crate::agents::MergeMethod;
use crate::cli::args::ArgCursor;
use crate::cli::common;
use crate::cli::context::InvocationContext;
use crate::cli::parser::{parse_task_address, TaskAddress};
use crate::cli::status::launch_released_after_done;
use crate::dispatch::exec::{home_router, way_of};
use crate::dispatch::{self, Released};
use crate::domain::{ApprovedAction, Brief, DomainState, TargetEnv, Task, TaskScope, OWNER};
use crate::signing::{OwnerKey, OwnerPublicKey};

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
        if parsed.task.is_some() || !what.is_empty() || !values.is_empty() {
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

/// Approve `what` for the task as it is right now. A task that waited for this alone starts.
pub fn run(
    target: TaskAddress,
    what: &What,
    state_dir: Option<PathBuf>,
    context: &InvocationContext,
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
    let looked_at = common::find_task(&board, target);
    // Asked before the lock is taken: it fetches.
    let at = match (what, looked_at) {
        (What::Launch, Some(task)) if context.home().is_none() => {
            base_commit(&board, task, &state_dir)
        }
        _ => None,
    };
    let looked_at = looked_at.map(|task| (task.id, task.execution_generation));
    let host_kind = context.host_kind();
    let actor = &context.actor;
    let is_home = context.home().is_none();
    let (approved, released, launches, token) = context
        .transition(&store, |state| {
            // Without one there is nothing to take back.
            let had_one =
                common::find_task(state, target).is_some_and(|task| task.approval.is_some());
            let approved = match (looked_at, &key) {
                (Some((id, generation)), Some(_)) if !is_still(state, id, generation) => {
                    Err(refused(
                        "task-changed",
                        format!(
                            "{} was changed meanwhile; look at it again",
                            target.display()
                        ),
                    ))
                }
                (_, key) => approve(state, target, what, at.clone(), key.as_ref()),
            };
            let changed = approved.is_ok() && (key.is_some() || had_one);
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

/// Whether a launch of the task `id` would still go by what it went by at `generation`.
fn is_still(state: &DomainState, id: uuid::Uuid, generation: u64) -> bool {
    let task = state.get(id);
    task.is_none_or(|task| task.execution_generation == generation)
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

/// Put the approval of `what` on the task as `state` has it, signed with `key`. Only
/// [`What::Withdraw`] needs none. Nothing is saved, nor started.
pub fn approve(
    state: &mut DomainState,
    target: TaskAddress,
    what: &What,
    base_commit: Option<String>,
    key: Option<&OwnerKey>,
) -> Result<Approved, ApproveError> {
    let task = common::find_task(state, target).filter(|task| !task.soft_deleted);
    let task = task.ok_or_else(|| {
        let name = target.display();
        refused("unknown-task", format!("{name} is not on the board"))
    })?;
    let id = task.id;
    let name = task
        .name()
        .map_or_else(|| target.display(), |name| name.to_string());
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
        What::Withdraw => {
            let changed = state.set_approval(id, None);
            changed.map_err(|error| ApproveError::Store(error.to_string()))?;
            return Ok(Approved {
                name,
                action: None,
                machine: String::new(),
                released: Vec::new(),
            });
        }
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
    let manifest = state
        .manifest_for(id, action)
        .map_err(|why| refused("nothing-to-approve", format!("{name}: {why}")))?;
    let machine = crate::domain::EnvId::of_device(manifest.runner_device_id);
    let machine = state.environment_name(&machine).to_string();
    let action = Some(manifest.action.name());
    let key = key.ok_or_else(no_key)?;
    let kept = state.set_approval(id, Some(key.sign(&manifest)));
    kept.map_err(|error| ApproveError::Store(error.to_string()))?;
    Ok(Approved {
        name,
        action,
        machine,
        released: Vec::new(),
    })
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
        for wrong in [
            "",
            "T5 T6",
            "T5 --again --clean",
            "T5 --key",
            "T5 --pr 42",
            "T5 --merge",
            "T5 --merge --pr 42",
            "T5 --merge --pr 42 --head ab12",
            "T5 --force",
        ] {
            assert!(parse(&args(wrong)).is_err(), "{wrong}");
        }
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
        let refused = run(target, &What::Launch, Some(dir.clone()), &context);
        assert!(owner_only(refused.expect_err("approval")));
        assert!(!dir.exists(), "no key was made either");
    }
}
