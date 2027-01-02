//! Capture pipeline: snapshot + user fields → domain create.
//!
//! Application path used by Capture UI. Creates only through Task Domain;
//! optional Task Store save when a store is provided.

use uuid::Uuid;

use crate::context::InvocationSnapshot;
use crate::domain::{
    normalize_thread, resolve_assignee, thread_refusal_message, Assignee, CheckoutMode,
    DomainError, DomainState, EnvId, EnvironmentWordError, Handle, TaskScope,
};
use crate::linked_branches::LinkedBranches;
use crate::store::{StoreError, TaskStore};

/// Task id returned by a successful capture (domain `Uuid`).
pub type TaskId = Uuid;

/// Failures from capture create and optional persist.
#[derive(Debug)]
pub enum CaptureError {
    Domain(DomainError),
    Store(StoreError),
    UnknownBase(String),
}

impl std::fmt::Display for CaptureError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            CaptureError::Domain(e) => write!(f, "{e}"),
            CaptureError::Store(e) => write!(f, "{e}"),
            CaptureError::UnknownBase(reason) => write!(f, "{reason}"),
        }
    }
}

impl std::error::Error for CaptureError {
    fn source(&self) -> Option<&(dyn std::error::Error + 'static)> {
        match self {
            CaptureError::Domain(e) => Some(e),
            CaptureError::Store(e) => Some(e),
            CaptureError::UnknownBase(_) => None,
        }
    }
}

impl From<DomainError> for CaptureError {
    fn from(value: DomainError) -> Self {
        CaptureError::Domain(value)
    }
}

impl From<StoreError> for CaptureError {
    fn from(value: StoreError) -> Self {
        CaptureError::Store(value)
    }
}

/// Create one task from a capture form submission.
///
/// - Scope: `scope_override` when set, else `snapshot.default_scope`.
/// - Provenance origin comes from the snapshot.
/// - `thread`, when supplied, is already normalized and enters the same create mutation.
/// - Empty/whitespace title is rejected by the domain; no task is created.
/// - When `store` is `Some`, persists domain state after a successful create.
pub fn capture_save(
    state: &mut DomainState,
    store: Option<&TaskStore>,
    snapshot: &InvocationSnapshot,
    title: impl AsRef<str>,
    notes: Option<String>,
    scope_override: Option<TaskScope>,
    thread: Option<String>,
) -> Result<TaskId, CaptureError> {
    let scope = scope_override.unwrap_or_else(|| snapshot.default_scope.clone());
    let id = state.create(title, notes, scope, snapshot.provenance, thread)?;
    if let Some(store) = store {
        // Merge with any concurrent writer before persist (board + capture).
        store.reload_merge_save(state)?;
    }
    Ok(id)
}

/// Board capture variant carrying validated assignment, environment, dispatch base, and due day
/// fields.
#[allow(clippy::too_many_arguments)]
pub fn capture_save_configured(
    state: &mut DomainState,
    store: Option<&TaskStore>,
    snapshot: &InvocationSnapshot,
    title: impl AsRef<str>,
    notes: Option<String>,
    scope_override: Option<TaskScope>,
    thread: Option<String>,
    assignee: Option<Assignee>,
    env: Option<EnvId>,
    base: Option<String>,
    checkout: Option<CheckoutMode>,
    due: Option<String>,
    branches: &LinkedBranches,
) -> Result<TaskId, CaptureError> {
    let scope = scope_override.unwrap_or_else(|| snapshot.default_scope.clone());
    // A bad day refuses before the create, so a refusal never leaves a half-made task behind.
    if let Some(text) = due.as_deref() {
        crate::domain::parse_due(text).map_err(DomainError::InvalidDue)?;
    }
    // So does an environment unlinked while the draft was open.
    if let Some(env) = env
        .as_ref()
        .filter(|env| !state.environments().contains_key(env))
    {
        return Err(DomainError::UnknownEnvironment(env.clone()).into());
    }
    // An expanded draft may change project after its !b token was lifted. Validate
    // again at save against the final destination, before any domain mutation.
    if let Some(branch) = base.as_deref() {
        branches
            .check(state, &scope, env.as_ref(), branch)
            .map_err(CaptureError::UnknownBase)?;
    }

    let id = state.create_configured(
        title,
        notes,
        scope,
        snapshot.provenance,
        thread,
        assignee,
        base,
    )?;
    state.set_env_on_create(id, env)?;
    state.set_checkout_on_create(id, checkout)?;
    state.set_due_on_create(id, due)?;
    if let Some(store) = store {
        store.reload_merge_save(state)?;
    }
    Ok(id)
}

/// Directives lifted from a quick-add title before capture.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct QuickAddTokens {
    pub title: String,
    pub scope: Option<TaskScope>,
    pub thread: Option<String>,
    pub assignee: Option<Assignee>,
    /// `!e vps`: the joined machine the new task runs on.
    pub env: Option<EnvId>,
    pub base: Option<String>,
    /// `!c branch`: where the new task's agent works.
    pub checkout: Option<CheckoutMode>,
    /// `!d 2026-11-30`: the new task's due day, already checked to be a real day.
    pub due: Option<String>,
    /// `!w T202`, repeatable: the tasks the new task runs after.
    pub after: Vec<u64>,
    /// `!w L-a3f2`: those of them that Home has not numbered yet.
    pub after_ids: Vec<Uuid>,
}

/// Lift only the destination (`!p`) and machine (`!e`) of a quick-add line, without validating
/// branches or touching Git/runners while the user is typing.
pub fn lift_quick_add_place(
    value: &str,
    domain: &DomainState,
    snapshot: Option<&InvocationSnapshot>,
    default_scope: &TaskScope,
) -> Result<(TaskScope, Option<EnvId>), String> {
    let words: Vec<&str> = value.split_whitespace().collect();
    let mut scope = None;
    let mut env = None;
    let mut index = 0;

    while let Some(word) = words.get(index) {
        match *word {
            "!p" => {
                let argument = quick_add_token_argument(&words, index);
                scope = Some(match argument {
                    Some(path) => {
                        let resolved = crate::scope::resolve_project_path(path, domain, snapshot)
                            .map_err(|error| error.message(path))?;
                        if domain.is_project_archived(&resolved) {
                            return Err(format!(
                                "project {} is archived",
                                domain.project_name(&resolved)
                            ));
                        }
                        TaskScope::Project { path: resolved }
                    }
                    None => TaskScope::Global,
                });
                index += usize::from(argument.is_some()) + 1;
            }
            "!e" => {
                let argument = quick_add_token_argument(&words, index);
                env = match argument {
                    Some(word) => {
                        Some(domain.find_environment(word).map_err(|error| match error {
                            EnvironmentWordError::Unknown => {
                                format!("the board knows no environment {word}")
                            }
                            EnvironmentWordError::Ambiguous => {
                                format!("more than one environment matches {word}")
                            }
                        })?)
                    }
                    None => None,
                };
                index += usize::from(argument.is_some()) + 1;
            }
            "!t" | "!a" | "!b" | "!c" | "!d" | "!w" => {
                let argument = quick_add_token_argument(&words, index);
                index += usize::from(argument.is_some()) + 1;
            }
            _ => {
                index += 1;
            }
        }
    }

    Ok((scope.unwrap_or_else(|| default_scope.clone()), env))
}

/// Lift and validate whitespace-delimited `!p`, `!t`, `!a`, `!e`, `!b`, `!c`, `!d`, and `!w`
/// directives.
///
/// Base validation uses the effective task destination and its machine, never the process
/// checkout.
pub fn lift_quick_add_tokens(
    value: &str,
    domain: &DomainState,
    snapshot: Option<&InvocationSnapshot>,
    default_scope: &TaskScope,
    agent_names: &[String],
    branches: &LinkedBranches,
) -> Result<QuickAddTokens, String> {
    let words: Vec<&str> = value.split_whitespace().collect();
    let mut title = Vec::new();
    let mut scope = None;
    let mut thread = None;
    let mut assignee = None;
    let mut env = None;
    let mut base = None;
    let mut checkout = None;
    let mut due = None;
    let mut after = Vec::new();
    let mut after_ids = Vec::new();
    let mut index = 0;

    while let Some(word) = words.get(index) {
        match *word {
            "!p" => {
                let argument = quick_add_token_argument(&words, index);
                scope = Some(match argument {
                    Some(path) => {
                        let resolved = crate::scope::resolve_project_path(path, domain, snapshot)
                            .map_err(|error| error.message(path))?;
                        if domain.is_project_archived(&resolved) {
                            return Err(format!(
                                "project {} is archived",
                                domain.project_name(&resolved)
                            ));
                        }
                        TaskScope::Project { path: resolved }
                    }
                    None => TaskScope::Global,
                });
                index += usize::from(argument.is_some()) + 1;
            }
            "!t" => {
                let argument = quick_add_token_argument(&words, index);
                thread = match argument {
                    Some(name) => Some(normalize_thread(name).map_err(thread_refusal_message)?),
                    None => None,
                };
                index += usize::from(argument.is_some()) + 1;
            }
            "!a" => {
                let argument = quick_add_token_argument(&words, index);
                // The name rule: you, an agent profile, or any other name for a person.
                assignee = match argument {
                    Some(name) => Some(
                        resolve_assignee(name, |name| {
                            agent_names.iter().any(|agent| agent == name)
                        })
                        .map_err(|error| {
                            thread_refusal_message(error).replacen("thread", "assignee", 1)
                        })?,
                    ),
                    None => None,
                };
                index += usize::from(argument.is_some()) + 1;
            }
            // `!e vps`: another machine, by name or id. Bare, the project says where.
            "!e" => {
                let argument = quick_add_token_argument(&words, index);
                env = match argument {
                    Some(word) => {
                        Some(domain.find_environment(word).map_err(|error| match error {
                            EnvironmentWordError::Unknown => {
                                format!("the board knows no environment {word}")
                            }
                            EnvironmentWordError::Ambiguous => {
                                format!("more than one environment matches {word}")
                            }
                        })?)
                    }
                    None => None,
                };
                index += usize::from(argument.is_some()) + 1;
            }
            "!b" => {
                let argument = quick_add_token_argument(&words, index);
                base = argument.map(str::to_owned);
                index += usize::from(argument.is_some()) + 1;
            }
            // `!c branch`: where its agent works. Bare, the settings say where.
            "!c" => {
                let argument = quick_add_token_argument(&words, index);
                checkout = match argument {
                    Some(word) => {
                        Some(CheckoutMode::parse(word).ok_or(QUICK_ADD_CHECKOUT_NEEDS_PLACE)?)
                    }
                    None => None,
                };
                index += usize::from(argument.is_some()) + 1;
            }
            // `!d 2026-11-30`: the due day. A new task has no day to clear, so a bare `!d`
            // refuses like a bare `!w`.
            "!d" => {
                let text = quick_add_token_argument(&words, index)
                    .ok_or_else(|| QUICK_ADD_DUE_NEEDS_DAY.to_string())?;
                due = Some(
                    crate::domain::parse_due(text)
                        .map_err(|error| format!("due {text}: {error}"))?,
                );
                index += 2;
            }
            // `!w T202`: run after T202 ("wait for"). Unknown or done tasks refuse.
            "!w" => {
                let word = quick_add_token_argument(&words, index).unwrap_or_default();
                if let Some(handle) = Handle::parse(word) {
                    let task = domain
                        .task_by_handle(handle)
                        .ok_or_else(|| format!("no task {handle}"))?;
                    match task.number {
                        // Home gave it one since.
                        Some(number) => lift_after(domain, &mut after, number)?,
                        None => {
                            domain
                                .check_after_ids(None, &[task.id])
                                .map_err(|error| error.to_string())?;
                            if !after_ids.contains(&task.id) {
                                after_ids.push(task.id);
                            }
                        }
                    }
                } else {
                    let number = crate::domain::parse_task_number(word)
                        .ok_or_else(|| "!w needs a task number like T12".to_string())?;
                    lift_after(domain, &mut after, number)?;
                }
                index += 2;
            }
            _ => {
                title.push(*word);
                index += 1;
            }
        }
    }

    if let Some(branch) = base.as_deref() {
        let scope = scope.as_ref().unwrap_or(default_scope);
        branches.check(domain, scope, env.as_ref(), branch)?;
    }

    Ok(QuickAddTokens {
        title: title.join(" "),
        scope,
        thread,
        assignee,
        env,
        base,
        checkout,
        due,
        after,
        after_ids,
    })
}

fn lift_after(domain: &DomainState, after: &mut Vec<u64>, number: u64) -> Result<(), String> {
    domain
        .check_new_after(&[number])
        .map_err(|error| error.to_string())?;
    if !after.contains(&number) {
        after.push(number);
    }
    Ok(())
}

/// The refusal for a `!c` with any other word after it.
pub const QUICK_ADD_CHECKOUT_NEEDS_PLACE: &str =
    "!c takes worktree or branch; !b is the base branch";

/// The refusal for a `!d` with no day after it.
pub const QUICK_ADD_DUE_NEEDS_DAY: &str = "!d needs a day like 2026-11-30";

fn quick_add_token_argument<'a>(words: &'a [&str], index: usize) -> Option<&'a str> {
    words.get(index + 1).copied().filter(|word| {
        !matches!(*word, "!p" | "!t" | "!a" | "!e" | "!b" | "!c" | "!d" | "!w")
            && !word.starts_with('#')
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::context::{build_snapshot, RawHostContext};
    use crate::domain::{HumanStatus, ProvenanceOrigin, TaskEventKind};
    use std::env;
    use std::fs;
    use std::path::PathBuf;
    use std::sync::atomic::{AtomicU64, Ordering};
    use std::time::{SystemTime, UNIX_EPOCH};

    static TEMP_SEQ: AtomicU64 = AtomicU64::new(0);

    fn temp_dir(label: &str) -> PathBuf {
        let nanos = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .expect("clock")
            .as_nanos();
        let seq = TEMP_SEQ.fetch_add(1, Ordering::Relaxed);
        env::temp_dir().join(format!("tsk-t9-{label}-{nanos}-{seq}"))
    }

    struct TempDirGuard(PathBuf);

    impl Drop for TempDirGuard {
        fn drop(&mut self) {
            let _ = fs::remove_dir_all(&self.0);
        }
    }

    fn project_snapshot(path: &str) -> InvocationSnapshot {
        InvocationSnapshot {
            default_scope: TaskScope::Project {
                path: path.to_string(),
            },
            this_repo: Some(PathBuf::from(path)),
            title_prefill: None,
            provenance: ProvenanceOrigin::Capture,
        }
    }

    fn global_snapshot() -> InvocationSnapshot {
        InvocationSnapshot {
            default_scope: TaskScope::Global,
            this_repo: None,
            title_prefill: None,
            provenance: ProvenanceOrigin::Capture,
        }
    }

    /// `!w`: a task number with or without `T`, repeatable and deduplicated; no argument, a
    /// word that is not a number, or another token in its place refuses, as do unknown and done
    /// tasks.
    #[test]
    fn w_tokens_lift_task_numbers_and_refuse_bad_arguments() {
        let mut state = DomainState::new();
        let ids: Vec<_> = ["first", "second", "done"]
            .iter()
            .map(|title| {
                state
                    .create(
                        title,
                        None,
                        TaskScope::Global,
                        ProvenanceOrigin::Manual,
                        None,
                    )
                    .expect("create")
            })
            .collect();
        state.assign_numbers_for_persistence();
        state.set_status(ids[2], HumanStatus::Done).expect("done");
        let lift = |line: &str| {
            lift_quick_add_tokens(
                line,
                &state,
                None,
                &TaskScope::Global,
                &[],
                &LinkedBranches::default(),
            )
        };

        let tokens = lift("Waits !w T1 !w 2 !w T1").expect("lift");
        assert_eq!(tokens.title, "Waits");
        assert_eq!(tokens.after, vec![1, 2], "repeatable, deduplicated");
        let needs = "!w needs a task number like T12".to_string();
        assert_eq!(lift("Waits !w").map(|_| ()), Err(needs.clone()));
        assert_eq!(lift("Waits !w abc").map(|_| ()), Err(needs.clone()));
        assert_eq!(lift("Waits !w !p").map(|_| ()), Err(needs));
        assert_eq!(
            lift("Waits !w T9").map(|_| ()),
            Err("T9 is not on the board".to_string())
        );
        assert_eq!(
            lift("Waits !w T3").map(|_| ()),
            Err("T3 is already done".to_string())
        );
    }

    /// `!d`: a real `YYYY-MM-DD` day is lifted out of the title; a day that does not exist, a
    /// malformed one, and a bare `!d` (or another token in its place) refuse.
    #[test]
    fn d_token_lifts_a_due_day_and_refuses_bad_or_missing_days() {
        let state = DomainState::new();
        let lift = |line: &str| {
            lift_quick_add_tokens(
                line,
                &state,
                None,
                &TaskScope::Global,
                &[],
                &LinkedBranches::default(),
            )
        };

        let tokens = lift("Ship it !d 2026-11-30 soon").expect("lift");
        assert_eq!(tokens.title, "Ship it soon");
        assert_eq!(tokens.due.as_deref(), Some("2026-11-30"));
        // A one-digit month and day are padded.
        assert_eq!(
            lift("pay !d 2020-8-8").expect("lift").due.as_deref(),
            Some("2020-08-08")
        );
        assert_eq!(lift("No day").expect("lift").due, None);
        assert_eq!(
            lift("Ship !d 2026-02-30").map(|_| ()),
            Err("due 2026-02-30: that day does not exist in the calendar".to_string())
        );
        assert_eq!(
            lift("Ship !d 30/11").map(|_| ()),
            Err("due 30/11: a due date is a day written YYYY-MM-DD".to_string())
        );
        let needs = Err(QUICK_ADD_DUE_NEEDS_DAY.to_string());
        assert_eq!(lift("Ship !d").map(|_| ()), needs);
        assert_eq!(lift("Ship !d !w T1").map(|_| ()), needs);
    }

    /// The configured create carries the lifted day onto the new task, and a bad day refuses
    /// before anything is created.
    #[test]
    fn configured_capture_sets_the_due_day_and_refuses_a_bad_one_before_creating() {
        let mut state = DomainState::new();
        let snapshot = project_snapshot("/unused/initial-repo");
        let id = capture_save_configured(
            &mut state,
            None,
            &snapshot,
            "Dated",
            None,
            Some(TaskScope::Global),
            None,
            None,
            None,
            None,
            None,
            Some("2026-11-30".into()),
            &LinkedBranches::default(),
        )
        .expect("create");
        assert_eq!(
            state.get(id).expect("task").due.as_deref(),
            Some("2026-11-30")
        );

        let before = serde_json::to_value(&state).unwrap();
        let result = capture_save_configured(
            &mut state,
            None,
            &snapshot,
            "Bad day",
            None,
            Some(TaskScope::Global),
            None,
            None,
            None,
            None,
            None,
            Some("2026-02-30".into()),
            &LinkedBranches::default(),
        );
        assert!(matches!(
            result,
            Err(CaptureError::Domain(DomainError::InvalidDue(_)))
        ));
        assert_eq!(serde_json::to_value(&state).unwrap(), before);
    }

    #[test]
    fn configured_capture_revalidates_base_against_final_scope_before_mutation() {
        let mut state = DomainState::new();
        let snapshot = project_snapshot("/unused/initial-repo");
        let before = state.clone();
        let result = capture_save_configured(
            &mut state,
            None,
            &snapshot,
            "Captured",
            None,
            Some(TaskScope::Global),
            None,
            None,
            None,
            Some("main".into()),
            None,
            None,
            &LinkedBranches::default(),
        );
        assert!(matches!(result, Err(CaptureError::UnknownBase(_))));
        assert_eq!(
            serde_json::to_value(state).unwrap(),
            serde_json::to_value(before).unwrap()
        );
    }

    #[test]
    fn default_create_uses_snapshot_project_scope() {
        let snap = project_snapshot("/repos/app");
        let mut state = DomainState::new();
        let id = capture_save(&mut state, None, &snap, "Ship capture", None, None, None)
            .expect("create");

        let task = state.get(id).expect("task");
        assert_eq!(
            task.scope,
            TaskScope::Project {
                path: "/repos/app".into(),
            }
        );
        assert_eq!(task.title, "Ship capture");
        assert_eq!(task.status, HumanStatus::Open);
        assert_eq!(task.provenance, ProvenanceOrigin::Capture);
        assert_eq!(state.tasks().len(), 1);
    }

    #[test]
    fn capture_creation_carries_supplied_normalized_thread() {
        let snap = project_snapshot("/repos/app");
        let mut state = DomainState::new();

        let id = capture_save(
            &mut state,
            None,
            &snap,
            "Threaded capture",
            None,
            None,
            Some("release-2026".into()),
        )
        .expect("create threaded capture");

        let task = state.get(id).expect("task");
        assert_eq!(task.thread.as_deref(), Some("release-2026"));
        assert_eq!(
            task.history
                .iter()
                .map(|event| event.kind)
                .collect::<Vec<_>>(),
            vec![TaskEventKind::Created]
        );
    }

    #[test]
    fn default_create_uses_snapshot_global_when_no_repo() {
        let snap = global_snapshot();
        let mut state = DomainState::new();
        let id =
            capture_save(&mut state, None, &snap, "Loose note", None, None, None).expect("create");
        assert_eq!(state.get(id).expect("task").scope, TaskScope::Global);
    }

    #[test]
    fn override_to_global_saves_global() {
        let snap = project_snapshot("/repos/app");
        let mut state = DomainState::new();
        let id = capture_save(
            &mut state,
            None,
            &snap,
            "Global instead",
            Some("notes".into()),
            Some(TaskScope::Global),
            None,
        )
        .expect("create");

        let task = state.get(id).expect("task");
        assert_eq!(task.scope, TaskScope::Global);
        assert_eq!(task.notes.as_deref(), Some("notes"));
    }

    #[test]
    fn override_to_other_project_path_saves_that_path() {
        let snap = project_snapshot("/repos/app");
        let mut state = DomainState::new();
        let other = TaskScope::Project {
            path: "/repos/other".into(),
        };
        let id = capture_save(
            &mut state,
            None,
            &snap,
            "Other project",
            None,
            Some(other.clone()),
            None,
        )
        .expect("create");

        assert_eq!(state.get(id).expect("task").scope, other);
    }

    #[test]
    fn empty_title_rejected_at_domain_boundary() {
        let snap = project_snapshot("/repos/app");
        let mut state = DomainState::new();
        let err = capture_save(&mut state, None, &snap, "   \t  ", None, None, None)
            .expect_err("empty title must fail");
        match err {
            CaptureError::Domain(DomainError::EmptyTitle) => {}
            other => panic!("expected EmptyTitle, got {other:?}"),
        }
        assert!(state.tasks().is_empty());
    }

    #[test]
    fn selection_provenance_and_title_from_snapshot_fields() {
        let raw = RawHostContext {
            cwd: Some("/tmp/nongit-selection".into()),
            selected_text: Some("from selection".into()),
            ..RawHostContext::default()
        };
        let snap = build_snapshot(&raw, PathBuf::from("/tmp/nongit-selection"));
        assert_eq!(snap.provenance, ProvenanceOrigin::Selection);

        let mut state = DomainState::new();
        // Title may still be user-edited; prefill is UI concern. Provenance stays Selection.
        let id = capture_save(&mut state, None, &snap, "from selection", None, None, None)
            .expect("create");
        let task = state.get(id).expect("task");
        assert_eq!(task.provenance, ProvenanceOrigin::Selection);
    }

    #[test]
    fn capture_save_persists_when_store_provided() {
        let dir = temp_dir("persist");
        fs::create_dir_all(&dir).expect("mkdir");
        let _guard = TempDirGuard(dir.clone());
        let store = TaskStore::new(&dir);

        let snap = project_snapshot("/repos/app");
        let mut state = DomainState::new();
        let id = capture_save(
            &mut state,
            Some(&store),
            &snap,
            "Persisted",
            None,
            None,
            None,
        )
        .expect("create+save");

        let reloaded = store.load().expect("load");
        let task = reloaded.get(id).expect("task on disk");
        assert_eq!(task.title, "Persisted");
        assert_eq!(
            task.scope,
            TaskScope::Project {
                path: "/repos/app".into(),
            }
        );
    }
}
