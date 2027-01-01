//! Board intent reducer, split into contiguous arm-group handlers in exact original order.

mod cards;
mod envs;
mod form;
mod navigation;
mod pickers;
mod quick_add;
mod search;
mod stage;
mod steps;
mod verbs;

use self::form::confirm_edit;
use self::stage::{
    enter_task_stage, leave_task_page, open_full_task_page, open_group_target, stage_left,
    stage_right,
};
use self::steps::{
    close_step_editor, confirm_add_step, move_capture_step_with_tab, move_step_with_tab,
    move_step_within_edit_group, open_capture_pending_step_editor, open_step_editor,
    page_step_delete, refuse_empty_step_rename, select_add_step, select_first_capture_step_or_add,
    select_first_step_from_page, select_last_capture_step, select_last_page_stop,
    select_last_step_for_edit, select_step_from_tab, selected_step, trail_tab, PageStepDelete,
};

/// Result of one contiguous arm-group handler in [`apply_board_intent`].
pub(super) enum ArmResult {
    /// An arm matched and returned early.
    Handled(IntentOutcome),
    /// An arm matched and broke out to the post-match sync + `Persist` tail.
    Fallthrough,
    /// No arm matched; pass the intent to the next group in original match order.
    Unhandled(BoardIntent),
}

use uuid::Uuid;

use crate::context::InvocationSnapshot;
use crate::dispatch::exec::BaseAt;
use crate::domain::{
    status_word, DomainError, DomainState, EnvId, HumanStatus, TaskScope, UndoEntry,
};
use crate::ui::edit::{delete_last_word, flatten_line_breaks};
use crate::ui::input::BoardIntent;
use crate::ui::mouse::BoardPopup;
use crate::ui::tier::FocusedSurface;

use super::commands::{resolve_board_command, CommandSurface};
use super::model::{
    BoardForm, BoardInputMode, BoardLocation, BoardModel, IntentOutcome, ProjectsView, Repository,
};

/// What the row says when an action that aims at the selection is asked for on a board that
/// has none. One wording, so the same refusal always reads the same way.
const NO_SELECTION: &str = "select a task first";
/// `@` with no `config.toml` profile: the picker would offer only **none**.
/// Enter on an empty `type a name…` row.
pub(crate) const TYPE_A_NAME_FIRST: &str = "type a name first";

fn base_target_project(domain: &DomainState, ids: &[Uuid]) -> Result<Repository, String> {
    for id in ids {
        let task = domain
            .get(*id)
            .ok_or_else(|| format!("unknown task {id}"))?;
        if let TaskScope::Project { .. } = &task.scope {
            return repository_of(domain, &task.scope, task.env.as_ref());
        }
    }
    Err("base requires a project task".to_string())
}

/// The repository a task in `scope`, sent to `env` itself, runs in.
fn repository_of(
    domain: &DomainState,
    scope: &TaskScope,
    env: Option<&EnvId>,
) -> Result<Repository, String> {
    if let Some(at) = BaseAt::of(domain, scope, env)? {
        return Ok(Repository::There(at));
    }
    let here = crate::git_base::repository_here(domain, scope)?;
    Ok(Repository::Here(here.to_path_buf()))
}

/// What the row says when Shift+Enter reaches a form as Ctrl+J (#125).
pub const SHIFT_ENTER_AS_CTRL_J_HINT: &str = "Shift+Enter sent Ctrl+J: check terminal keys";

fn take_verb_targets(model: &mut BoardModel) -> (Vec<Uuid>, bool) {
    let bulk = model.task_list_owns_input() && model.mark_mode_active() && model.marked_count() > 0;
    let targets = model.verb_target_ids();
    model.clear_marks();
    (targets, bulk)
}

/// Whether `ctrl+s` moves a task in `status` to started. A blocked task starts too: its block
/// closes as an unblock in the same save and the same undo entry.
pub fn ctrl_s_starts(status: HumanStatus) -> bool {
    matches!(
        status,
        HumanStatus::Open | HumanStatus::Ready | HumanStatus::Blocked
    )
}

/// Why `ctrl+s` leaves the one cursor task `label` in `status` alone, for the status row.
fn ctrl_s_refusal(label: &str, status: HumanStatus) -> String {
    match status {
        HumanStatus::Review => format!("{label} is in review: ctrl+r or the task page"),
        HumanStatus::Done => format!("{label} is done: ctrl+n or ctrl+o reopens it"),
        _ => format!("{label} is already started"),
    }
}

/// Block and review targets without their done tasks, and how many were dropped.
fn without_done(domain: &DomainState, targets: Vec<Uuid>) -> (Vec<Uuid>, usize) {
    let count = targets.len();
    let rest: Vec<Uuid> = targets
        .into_iter()
        .filter(|id| {
            !domain
                .get(*id)
                .is_some_and(|task| task.status == HumanStatus::Done)
        })
        .collect();
    let skipped = count - rest.len();
    (rest, skipped)
}

/// The status row's note for a marked set whose done tasks a block or review skipped.
fn note_skipped_done(model: &mut BoardModel, skipped: usize) {
    if skipped > 0 {
        model.set_message(format!(
            "skipped {skipped} done (ctrl+n or ctrl+o reopens them)"
        ));
    }
}

/// What one `ctrl+u` reverts, read from the top entry before it is undone: the action word, the
/// tasks it is about, and, for a done, the tasks it started that go back to ready.
struct UndoNote {
    action: &'static str,
    subjects: Vec<Uuid>,
    released: Vec<Uuid>,
    /// Every other task the entry touches (a deletion's unlinked `after` lists).
    others: Vec<Uuid>,
    /// Tasks that were started before the undo: only these can leave a running agent behind.
    was_started: Vec<Uuid>,
    restores_status: bool,
    /// What the undo says instead when it only moves a name on or off the assignee picker.
    name_note: Option<String>,
}

/// The board's word for the action an undo leaf recorded. `domain` is the state before the
/// undo, which still shows what the action did (a block card versus a review card).
fn undo_action_word(domain: &DomainState, leaf: &UndoEntry) -> &'static str {
    match leaf {
        UndoEntry::Complete { .. } => "done",
        UndoEntry::SoftDelete { .. } => "delete",
        UndoEntry::Archive {
            previous: false, ..
        } => "archive",
        UndoEntry::Archive { previous: true, .. } => "unarchive",
        UndoEntry::Start { .. } => "start",
        UndoEntry::Status { .. } => "status",
        UndoEntry::Block { id, .. } => {
            if domain
                .get(*id)
                .is_some_and(|task| task.status == HumanStatus::Review)
            {
                "review"
            } else {
                "block"
            }
        }
        UndoEntry::Assign { .. } => "assignee",
        UndoEntry::SetBase { .. } => "base",
        UndoEntry::SetEnv { .. } => "environment",
        UndoEntry::SetAfter { .. } => "after",
        UndoEntry::SetOn { .. } => "waiting on",
        UndoEntry::Steps { .. } => "steps",
        UndoEntry::Artifacts { .. } => "artifacts",
        UndoEntry::EditRecord { previous, .. } => {
            if previous.is_review() {
                "review edit"
            } else {
                "block edit"
            }
        }
        UndoEntry::HideAssignee { .. } => "remove",
        UndoEntry::ShowAssignee { .. } => "assignee",
        UndoEntry::ProjectTitle { .. } => "project title",
        UndoEntry::Batch { .. } => "undo",
    }
}

fn leaf_target(leaf: &UndoEntry) -> Option<Uuid> {
    leaf.targets().first().map(|(id, _)| *id)
}

impl UndoNote {
    fn read(domain: &DomainState, entry: &UndoEntry) -> Option<Self> {
        let leaves = entry.leaf_entries();
        let first = *leaves.first()?;
        let kind = std::mem::discriminant(first);
        let mut subjects = Vec::new();
        let mut released = Vec::new();
        let mut others = Vec::new();
        for leaf in &leaves {
            let Some(id) = leaf_target(leaf) else {
                continue;
            };
            if std::mem::discriminant(*leaf) == kind {
                if !subjects.contains(&id) {
                    subjects.push(id);
                }
            } else if matches!(first, UndoEntry::Complete { .. })
                && matches!(leaf, UndoEntry::Start { .. })
            {
                if !released.contains(&id) {
                    released.push(id);
                }
            } else if !others.contains(&id) {
                others.push(id);
            }
        }
        others.retain(|id| !subjects.contains(id) && !released.contains(id));
        let was_started = subjects
            .iter()
            .chain(&released)
            .copied()
            .filter(|id| {
                domain
                    .get(*id)
                    .is_some_and(|task| task.status == HumanStatus::Started)
            })
            .collect();
        Some(Self {
            action: undo_action_word(domain, first),
            subjects,
            released,
            others,
            was_started,
            restores_status: matches!(
                first,
                UndoEntry::Complete { .. }
                    | UndoEntry::Start { .. }
                    | UndoEntry::Status { .. }
                    | UndoEntry::Block { .. }
            ),
            name_note: match first {
                UndoEntry::HideAssignee { name, .. } => Some(format!(
                    "{} back on the list",
                    crate::domain::display_name(name)
                )),
                UndoEntry::ShowAssignee { name, .. } => Some(format!(
                    "{} removed from the list",
                    crate::domain::display_name(name)
                )),
                UndoEntry::ProjectTitle { path, previous, .. } => Some(format!(
                    "project title undone \u{b7} {}",
                    previous
                        .as_deref()
                        .unwrap_or_else(|| crate::ui::render::short_project(path))
                )),
                _ => None,
            },
        })
    }

    /// `done undone · T202 back to started · T203 back to ready · @claude kept running`, read
    /// from the state after the undo.
    fn message(&self, domain: &DomainState) -> String {
        if let Some(note) = &self.name_note {
            return note.clone();
        }
        let mut message = format!(
            "{} undone · {}",
            self.action,
            task_names(domain, &self.subjects)
        );
        if self.restores_status {
            if let [id] = self.subjects.as_slice() {
                if let Some(task) = domain.get(*id) {
                    message.push_str(&format!(" back to {}", status_word(task.status)));
                }
            }
        }
        if !self.released.is_empty() {
            message.push_str(&format!(
                " · {} back to ready",
                task_names(domain, &self.released)
            ));
        }
        // Undo never stops an agent: a task the undo takes out of started (the board's `◉`
        // rule: started with a live dispatch) leaves its agent running.
        let mut running: Vec<String> = self
            .was_started
            .iter()
            .filter(|_| self.restores_status)
            .filter_map(|id| domain.get(*id))
            .filter(|task| task.status != HumanStatus::Started)
            .filter(|task| task.dispatch.as_ref().is_some_and(|record| !record.cleaned))
            .filter_map(|task| task.agent_assignee().map(str::to_string))
            .collect();
        running.sort();
        running.dedup();
        for assignee in running {
            message.push_str(&format!(" · @{assignee} kept running"));
        }
        message
    }
}

/// `T3`, `T3, T4, T5`, or `5 tasks`: the tasks an undo is about, the way the board names them.
fn task_names(domain: &DomainState, ids: &[Uuid]) -> String {
    if ids.len() > 3 {
        return format!("{} tasks", ids.len());
    }
    let mut ids = ids.to_vec();
    ids.sort_by_key(|id| {
        domain
            .get(*id)
            .and_then(|task| task.number)
            .unwrap_or(u64::MAX)
    });
    let names: Vec<String> = ids
        .iter()
        .map(|id| {
            domain
                .get(*id)
                .and_then(crate::domain::Task::board_identifier)
                .unwrap_or_else(|| "a task".to_string())
        })
        .collect();
    if names.is_empty() {
        "nothing".to_string()
    } else {
        names.join(", ")
    }
}

/// The status row when the undo stack is empty.
const NOTHING_TO_UNDO: &str = "nothing to undo";

/// The refusal when **chain in order** has fewer than two marked tasks to chain.
const CHAIN_NEEDS_MARKS: &str = "mark two or more tasks, in order, to chain them";

/// What the row says when an Undo is refused because its target moved on.
///
/// The domain's [`DomainError::StaleUndo`] names the task by uuid, which is right for a log
/// line but means nothing on the board. The row names the task the way the board paints it,
/// says which recorded action went stale, adds the visible change that most likely caused it
/// (an archive is the common one), and states that nothing moved, naming every task of a
/// marked set's entry.
fn stale_undo_message(domain: &DomainState, id: Uuid) -> String {
    let task = domain.get(id);
    let subject = task
        .and_then(crate::domain::Task::board_identifier)
        .unwrap_or_else(|| "this task".to_string());
    let entry = domain.last_undo();
    let leaf = entry.and_then(|entry| {
        entry
            .leaf_entries()
            .into_iter()
            .find(|leaf| leaf_target(leaf) == Some(id))
    });
    let since = match leaf {
        Some(UndoEntry::Complete { .. }) => "since it was completed",
        Some(UndoEntry::SoftDelete { .. }) => "since it was deleted",
        Some(UndoEntry::Archive {
            previous: false, ..
        }) => "since it was archived",
        Some(UndoEntry::Archive { previous: true, .. }) => "since it was unarchived",
        Some(UndoEntry::Start { .. }) => "since it was started",
        Some(UndoEntry::Status { .. }) => "since its status change",
        Some(UndoEntry::Block { .. }) => "since its block or review",
        Some(UndoEntry::Assign { .. }) => "since it was assigned",
        Some(UndoEntry::SetBase { .. }) => "since its base change",
        Some(UndoEntry::SetEnv { .. }) => "since its environment change",
        Some(UndoEntry::SetAfter { .. }) => "since its after change",
        Some(UndoEntry::SetOn { .. }) => "since its waiting-on change",
        Some(UndoEntry::Steps { .. }) => "since its step change",
        Some(UndoEntry::Artifacts { .. }) => "since its artifact change",
        Some(UndoEntry::EditRecord { .. }) => "since its block or review edit",
        Some(
            UndoEntry::HideAssignee { .. }
            | UndoEntry::ShowAssignee { .. }
            | UndoEntry::ProjectTitle { .. }
            | UndoEntry::Batch { .. },
        )
        | None => "since the undoable action",
    };
    let cause = task.and_then(|task| match leaf {
        Some(UndoEntry::Archive {
            previous: false, ..
        }) if !task.archived => Some("unarchived"),
        Some(UndoEntry::Archive { .. }) => None,
        _ if task.archived => Some("archived"),
        Some(UndoEntry::Complete { .. }) if task.soft_deleted => Some("deleted"),
        Some(UndoEntry::Complete { .. }) if task.status != HumanStatus::Done => Some("reopened"),
        Some(UndoEntry::SoftDelete { .. }) if !task.soft_deleted => Some("restored"),
        _ => None,
    });
    let cause = cause.map(|cause| format!(" ({cause})")).unwrap_or_default();
    let note = entry.and_then(|entry| UndoNote::read(domain, entry));
    match note {
        // An entry about more than the task that moved on names what it would have undone:
        // `done of T1 not undone: T2 changed since it was started`.
        Some(note)
            if note.subjects != [id] || !note.released.is_empty() || !note.others.is_empty() =>
        {
            let extras: Vec<Uuid> = note
                .released
                .iter()
                .chain(&note.others)
                .copied()
                .filter(|extra| *extra != id)
                .collect();
            let with = if extras.is_empty() {
                String::new()
            } else {
                format!(" (with {})", task_names(domain, &extras))
            };
            format!(
                "{} of {}{with} not undone: {subject} changed {since}{cause}",
                note.action,
                task_names(domain, &note.subjects)
            )
        }
        _ => format!("{subject} changed {since}{cause}; nothing undone"),
    }
}

/// A **mutating board action**: an intent this reducer may report as persisting domain
/// state, and so the one predicate every rule about mutating actions reads.
///
/// The board loop uses it to decide whether a save baseline has to be loaded before the
/// intent is applied, and [`apply_intent`] uses it to time the delete recovery notice
///. Both read this list rather than keeping one of their own, so the pinned
/// definition and the classification cannot drift apart.
pub fn board_intent_may_persist(model: &BoardModel, intent: &BoardIntent) -> bool {
    // The mouse route recurses into ConfirmListPicker inside the reducer, so the outer
    // intent is the one the save baseline is decided on.
    // A click in the task picker only pins or unpins; shift+Enter is its one save.
    let picker_click_pins = matches!(intent, BoardIntent::SelectListOption(_))
        && model.list_picker_kind() == Some(crate::ui::board::ListPickerKind::After);
    let picker_assignment = matches!(
        intent,
        BoardIntent::ConfirmListPicker | BoardIntent::SelectListOption(_)
    ) && !picker_click_pins
        && model.ui.base_mode() == BoardInputMode::ListPicker
        && matches!(
            model.list_picker_kind(),
            Some(
                crate::ui::board::ListPickerKind::Assignee
                    | crate::ui::board::ListPickerKind::WaitingOn
                    | crate::ui::board::ListPickerKind::Base
                    | crate::ui::board::ListPickerKind::Env
                    | crate::ui::board::ListPickerKind::After
            )
        );
    picker_assignment
        || matches!(
            intent,
            BoardIntent::ConfirmEdit
                | BoardIntent::ConfirmEditNext
                | BoardIntent::SetStatus(_)
                | BoardIntent::Complete
                | BoardIntent::Reopen
                | BoardIntent::SoftDelete
                | BoardIntent::Undo
                | BoardIntent::UndoDelete
                | BoardIntent::File
                | BoardIntent::LaunchUnarchive
                | BoardIntent::PrimaryVerb
                | BoardIntent::DispatchAgain
                | BoardIntent::ApproveLaunch
                | BoardIntent::ConfirmDispatch
                | BoardIntent::StartWithoutRelaunch
                | BoardIntent::ConfirmCleanup
                | BoardIntent::KeepCleanup
                | BoardIntent::ToggleBlock
                | BoardIntent::BlockCardConfirm
                | BoardIntent::ReplySave
                | BoardIntent::ReplySaveUnblock
                | BoardIntent::PageReplyUnblock
                | BoardIntent::ReplySaveStart
                | BoardIntent::ReplySaveBeforeLaunch
                | BoardIntent::ToggleReview
                | BoardIntent::CycleCheck
                | BoardIntent::ClickCheck(_)
                | BoardIntent::ReplyApprove
                | BoardIntent::ApproveReview(_)
                | BoardIntent::ToggleStep
                | BoardIntent::MoveStepUp
                | BoardIntent::MoveStepDown
                | BoardIntent::QuickAddSave
                | BoardIntent::QuickAddSaveNext
                | BoardIntent::ChainAfter
                | BoardIntent::RemoveAssigneeName
                | BoardIntent::ListPickerUndo
                | BoardIntent::ConfirmProjectTitle
        )
}

/// `ctrl+u` on the picker's main tab: undo the top entry when it is a title change, else
/// nothing (the main tab's `ctrl+u` stays inert for every other undo).
fn undo_project_title_in_picker(
    domain: &mut DomainState,
    model: &mut BoardModel,
) -> Result<IntentOutcome, DomainError> {
    let Some(entry @ UndoEntry::ProjectTitle { .. }) = domain.last_undo().cloned() else {
        return Ok(IntentOutcome::None);
    };
    let note = UndoNote::read(domain, &entry);
    match domain.undo() {
        Ok(()) => {}
        Err(DomainError::StaleProjectUndo(path)) => {
            model.set_message(format!(
                "{} changed since its title change; nothing undone",
                domain.project_name(&path)
            ));
            return Ok(IntentOutcome::None);
        }
        Err(error) => return Err(error),
    }
    model.sync_from_domain(domain);
    if let Some(note) = note {
        model.set_message(note.message(domain));
    }
    Ok(IntentOutcome::Persist)
}

/// The chrome row's lifetime rule, in one place.
///
/// The row carries two different things with two different lifetimes: the **message**, which
/// is feedback about the action the user just took, and the **delete recovery notice**, which
/// outlives its action on purpose so the way back stays on screen. Every event:
///
/// - **an edit opens** — the message is cleared (a refusal left by an earlier action would
///   read as a refusal of an edit nobody has attempted yet); the notice is kept, because
///   opening an edit is not a mutating action and says the notice survives one.
///   Applied by the two `BeginEdit…` arms, which know whether a field actually opened.
/// - **an edit is cancelled** — the message is cleared, for the same reason in reverse: the
///   refusal explained a field that is now gone; the notice is kept. Applied by the
///   `CancelEdit` arm.
/// - **a mutating board action** — *both* are cleared, and only here. The notice because
///   says so; the message because it was feedback about an earlier action, and a
///   message left standing would be read as this action's answer. Whatever the action then
///   reports (a confirmation, a refusal, the stale-undo message) owns the row on its own,
///   because this clearing happens before the intent is applied. The exception is an action
///   that **refused**: clears the notice for a change, and a refusal is not one, so
///   [`apply_intent`] puts the notice back whenever the intent it ran reported nothing to
///   persist: a refused Undo or Done keeps the way back it never spent. That is one rule at one
///   place rather than a per-arm exception, and it reads off the same outcome the caller
///   persists on.
/// - **the cursor or the lens moves** (a different selected row or project, another
///   destination or View, the done drawer opening or closing) — the notice is cleared: it
///   reported the delete, and the user has moved on. The message is left alone. Applied by
///   [`apply_intent`] from the state before and after a non-mutating intent, so a mouse
///   click and a key move are the same event. The footer's undo seat
///   ([`BoardModel::undo_hint`]) is not the notice and stays while its entry is live.
/// - **a few seconds pass** — the notice is cleared ([`BoardModel::expire_delete_notice`],
///   on the idle tick), so a delete with nothing after it does not hold the row forever.
/// - **any other action** — both are left exactly as they are.
///
/// Three events outside this reducer touch the notice. A change that this terminal made or took back
/// in the same Home on another view of it takes it down ([`BoardModel::clear_delete_notice_for`]): its
/// undo would be for something else. A failed save
/// ([`BoardModel::begin_save_recovery`]) *suspends* it, because a deletion that did not
/// reach disk has nothing to undo, and a successful Retry
/// ([`BoardModel::end_save_recovery`]) puts it back. An open command surface *covers* the
/// notice for as long as it is open
/// ([`BoardModel::visible_delete_notice`]): the notice is not taken down, but for that
/// duration it is genuinely not painted, which is the cost of the row never advertising a
/// click the modal surface would swallow.
///
/// When both channels are set the row carries **both**, notice first, message second, legend
/// last (see [`fit_chrome_row`]). Nothing on this row wins by taking another thing off it.
fn apply_chrome_row_lifetime(model: &mut BoardModel, intent: &BoardIntent) {
    if board_intent_may_persist(model, intent) {
        model.clear_delete_notice();
        model.clear_message();
    }
}

/// Apply a board intent to domain + model.
///
/// Mutating intents call Task Domain only. Caller persists with Task Store when outcome is
/// [`IntentOutcome::Persist`]. The capture snapshot is retained by the form.
/// Intents the read-only archived focus refuses (AC-42): everything that would mutate a
/// task or open a capture/edit surface. `Undo` is excluded: it is the unarchive route.
fn read_only_focus_refuses(model: &BoardModel, intent: &BoardIntent) -> bool {
    if matches!(intent, BoardIntent::Undo) {
        return false;
    }
    if board_intent_may_persist(model, intent) {
        return true;
    }
    matches!(
        intent,
        BoardIntent::OpenCapture
            | BoardIntent::ExpandQuickAdd
            | BoardIntent::BeginEditTitle
            | BoardIntent::BeginEditNotes
            | BoardIntent::BeginEditScope
            | BoardIntent::OpenAssigneePicker
            | BoardIntent::OpenBasePicker
            | BoardIntent::OpenEnvPicker
            | BoardIntent::OpenAfterPicker
            | BoardIntent::OpenOnPicker
            | BoardIntent::LaunchReviewer
            | BoardIntent::BeginAddStep
            | BoardIntent::BeginAppendStep
            | BoardIntent::ToggleThreadEditing
            | BoardIntent::ToggleDueEditing
            | BoardIntent::FormCycleScope
            // AC-44: Tab, shift+Tab, a field click, and the step cursor are edit
            // entries on the task page, so the read-only page refuses them too.
            | BoardIntent::FormFocusNext
            | BoardIntent::FormFocusPrev
            | BoardIntent::FocusFormField(_)
            | BoardIntent::FocusFormCursor(_, _, _)
            | BoardIntent::SelectStep(_)
    )
}

pub fn apply_intent(
    domain: &mut DomainState,
    model: &mut BoardModel,
    intent: BoardIntent,
    snapshot: Option<&InvocationSnapshot>,
) -> Result<IntentOutcome, DomainError> {
    // A successful quick add remains emphasized only until the next input intent.
    model.clear_saved_task();
    // Mark-then-confirm (AC-11): any intent other than the delete verb's own
    // confirmation routes clears an armed steps delete mark. Command confirmations
    // are excluded here because they recurse below as the intent they resolved to, which
    // then faces this same rule as itself.
    if model.chrome.pending_delete.is_some()
        && !matches!(
            intent,
            BoardIntent::SoftDelete | BoardIntent::ConfirmCommand | BoardIntent::SelectCommand(_)
        )
    {
        model.chrome.clear_pending_delete();
    }
    if model.empty_add_step_editor()
        && !matches!(
            intent,
            BoardIntent::EditInsert(_)
                | BoardIntent::EditInsertText(_)
                | BoardIntent::EditBackspace
                | BoardIntent::EditDeleteForward
                | BoardIntent::EditMoveLeft
                | BoardIntent::EditMoveRight
                | BoardIntent::EditMoveLineStart
                | BoardIntent::EditMoveLineEnd
                | BoardIntent::EditMoveWordLeft
                | BoardIntent::EditMoveWordRight
                | BoardIntent::EditDeleteWordLeft
                | BoardIntent::EditDeleteWordRight
                | BoardIntent::EditDeleteToLineStart
                | BoardIntent::EditDeleteToLineEnd
                | BoardIntent::ConfirmEdit
                | BoardIntent::ConfirmEditNext
                | BoardIntent::CancelEdit
                | BoardIntent::ShiftEnterAsCtrlJ
                | BoardIntent::BeginAddStep
                | BoardIntent::BeginAppendStep
                // The delete verb discards the row itself; parked first, it would fall
                // through to the step above or the task.
                | BoardIntent::SoftDelete
        )
    {
        let _ = model.park_rename_step_draft();
    }
    if !model.task_editing()
        && model
            .form
            .as_ref()
            .is_some_and(|form| form.steps.delete_mark.is_some())
        && !matches!(
            intent,
            BoardIntent::SoftDelete | BoardIntent::ConfirmCommand | BoardIntent::SelectCommand(_)
        )
    {
        if let Some(form) = model.form.as_mut() {
            form.steps.delete_mark = None;
        }
        // The press-again hint lives exactly as long as the mark it explains
        // (AC-23): the intervening intent that disarms the mark takes the footer
        // message down with it, before whatever the intent itself has to report.
        model.clear_message();
    }
    // AC-42: the read-only archived focus refuses every mutating verb before the reducer
    // sees it. `Undo` is the one way out (it unarchives, AC-43), and navigation, peek,
    // the drawer, the palette, help and the picker all stay live.
    // An open popup owns its own intents (the picker's ctrl+f/ctrl+u, the palette, the
    // launch card, help), so the read-only gate stands down while one is up: otherwise it
    // would refuse a picker verb in the name of the project behind the card.
    if model.is_home_closed() && read_only_focus_refuses(model, &intent) {
        // The status row says why, once nothing covers it.
        model.clear_message();
        return Ok(IntentOutcome::None);
    }
    if model.focus_is_archived()
        && model.popup() == BoardPopup::None
        && model.ui.project_picker().is_none()
        && model.command_surface() == CommandSurface::None
        && read_only_focus_refuses(model, &intent)
    {
        if let Some(refusal) = model.archived_focus_refusal() {
            model.set_message(refusal);
        }
        return Ok(IntentOutcome::None);
    }
    let notice_before = (model.chrome.delete.clone(), model.chrome.delete_expires_at);
    let mutating = board_intent_may_persist(model, &intent);
    if mutating {
        model.chrome.undo_hint_before_save = model.chrome.undo_hint.clone();
    }
    let place_before = BoardPlace::of(model);
    let result = apply_board_intent(domain, model, intent, snapshot);
    // A command confirmation carries no lifetime of its own: it recurses with the command it
    // resolved to, and that intent is classified on the way through, so it is the recursion
    // that restores.
    if mutating && !matches!(result, Ok(IntentOutcome::Persist)) {
        model.chrome.delete = notice_before.0;
        model.chrome.delete_expires_at = notice_before.1;
    }
    if !mutating && BoardPlace::of(model) != place_before {
        model.clear_delete_notice();
    }
    result
}

/// Where the user is looking: the cursor and the lens it moves in. A change between two
/// intents is "moving on" for the chrome-row lifetime rule ([`apply_chrome_row_lifetime`]).
#[derive(PartialEq)]
struct BoardPlace {
    selection: Option<Uuid>,
    location: BoardLocation,
    view: ProjectsView,
    project_row: usize,
    drawer_open: bool,
}

impl BoardPlace {
    fn of(model: &BoardModel) -> Self {
        Self {
            selection: model.selection_id,
            location: model.board_location.clone(),
            view: model.projects_view.clone(),
            project_row: model.projects_selected,
            drawer_open: model.drawer_open,
        }
    }
}

fn apply_board_intent(
    domain: &mut DomainState,
    model: &mut BoardModel,
    intent: BoardIntent,
    snapshot: Option<&InvocationSnapshot>,
) -> Result<IntentOutcome, DomainError> {
    // While the task page owns input, its verbs act on the page's own task: keep the
    // selection pinned to the bound id, whatever deck visibility did to it meanwhile
    // (a completed task leaves the list, but the page and its verbs stay on it).
    //
    // Closing the page ENDS that contract, so the closing intents are excluded. Pinning
    // through the close left `selection_id` on a task that had just left the deck (complete
    // the page's task with `d`, then Esc): the board then painted no highlighted row while
    // the pin still named the hidden task, and the next `space` or `d` mutated something the
    // user could not see. Excluding them lets `reanchor_selection` move the pin to a visible
    // row, which is what it already does for every other way a task leaves the deck.
    if model.focused_surface() == FocusedSurface::Task
        && model.ui.base_mode() == BoardInputMode::TaskPage
        && matches!(
            intent,
            BoardIntent::SelectNext | BoardIntent::SelectPrev | BoardIntent::SelectIndex(_)
        )
    {
        return Ok(IntentOutcome::None);
    }
    let closes_the_page = matches!(
        intent,
        BoardIntent::CloseLayer | BoardIntent::OpenTaskPage | BoardIntent::StageLeft
    );
    // A focused task page acts on its own task: bind the selection to it before the intent,
    // so verbs and pickers reach the page's task even when the board does not paint it (a
    // `before` link to a done task with the drawer shut opens without moving the board).
    if model.focused_surface() == FocusedSurface::Task
        && !closes_the_page
        && matches!(
            model.ui.base_mode(),
            BoardInputMode::TaskPage
                | BoardInputMode::EditTitle
                | BoardInputMode::EditNotes
                | BoardInputMode::EditScope
                | BoardInputMode::EditAssignee
                | BoardInputMode::SelectBase
                | BoardInputMode::SelectEnv
                | BoardInputMode::SelectAfter
                | BoardInputMode::FormDropdown
        )
    {
        if let Some(bound) = model
            .form
            .as_ref()
            .filter(|form| form.is_task())
            .and_then(BoardForm::task_id)
        {
            model.selection_id = Some(bound);
        }
    }
    // What this intent does to the chrome row, decided once, before it is applied.
    apply_chrome_row_lifetime(model, &intent);

    // A command surface is a dispatch surface: any real intent closes it first, so the
    // reducer below runs exactly as it does for the direct keyboard or chip route.
    // CloseLayer owns the progressive dismiss order, including the command
    // surface as its first layer, so it must not be pre-cleared here.
    if !matches!(
        intent,
        BoardIntent::OpenCommandPalette
            | BoardIntent::CommandNext
            | BoardIntent::CommandPrev
            | BoardIntent::CommandQueryInsert(_)
            | BoardIntent::CommandQueryInsertText(_)
            | BoardIntent::CommandQueryBackspace
            | BoardIntent::CommandQueryDeleteWord
            | BoardIntent::ConfirmCommand
            | BoardIntent::SelectCommand(_)
            | BoardIntent::CloseLayer
    ) {
        model.close_command_surface();
    }

    let mut intent = intent;
    intent = match intent {
        BoardIntent::BeginEditProjectTitle => {
            model.begin_project_title_edit();
            return Ok(IntentOutcome::None);
        }
        BoardIntent::ConfirmProjectTitle => {
            return super::project_title::confirm_project_title(domain, model);
        }
        BoardIntent::CancelProjectTitle => {
            model.cancel_project_title_edit();
            return Ok(IntentOutcome::None);
        }
        BoardIntent::OpenCommandPalette => {
            if model.ui.project_picker().is_some() {
                return Ok(IntentOutcome::None);
            }
            model.open_command_surface(CommandSurface::Palette);
            return Ok(IntentOutcome::None);
        }
        BoardIntent::CommandNext => {
            model.move_command_selection(true);
            return Ok(IntentOutcome::None);
        }
        BoardIntent::CommandPrev => {
            model.move_command_selection(false);
            return Ok(IntentOutcome::None);
        }
        BoardIntent::CommandQueryInsert(character) => {
            if let Some(palette) = model.ui.palette_mut() {
                palette.query.push(character);
                palette.selected = 0;
            }
            return Ok(IntentOutcome::None);
        }
        BoardIntent::CommandQueryInsertText(text) => {
            if let Some(palette) = model.ui.palette_mut() {
                // The query is a single search line, so each pasted break becomes one space
                // rather than gluing the words on either side of it together (as Title does).
                palette.query.push_str(&flatten_line_breaks(&text));
                palette.selected = 0;
            }
            return Ok(IntentOutcome::None);
        }
        BoardIntent::CommandQueryBackspace | BoardIntent::CommandQueryDeleteWord => {
            if let Some(palette) = model.ui.palette_mut() {
                if intent == BoardIntent::CommandQueryDeleteWord {
                    delete_last_word(&mut palette.query);
                } else {
                    palette.query.pop();
                }
                palette.selected = 0;
            }
            return Ok(IntentOutcome::None);
        }
        BoardIntent::CloseCommandSurface => return Ok(IntentOutcome::None),
        // The app loop performs the OSC 52 write so pure reducer tests stay terminal-free.
        BoardIntent::CopyTaskNumber(_) => return Ok(IntentOutcome::None),
        // The app loop starts the opener, so pure reducer tests never launch a browser.
        BoardIntent::OpenArtifact | BoardIntent::OpenArtifactAt(_) | BoardIntent::OpenDiff => {
            return Ok(IntentOutcome::None)
        }
        BoardIntent::ConfirmCommand | BoardIntent::SelectCommand(_) => {
            // Resolve to the existing intent, then run that exact route. `SelectCommand`
            // reaches here only defensively: every real caller -- the key, paste and
            // mouse routes, and `apply_board_intent_with_save_recovery` -- already runs it
            // through `resolve_board_command` before an intent gets this far, exactly as
            // they already do for `ConfirmCommand`; this arm just keeps a direct
            // `apply_intent` call (as tests make) from skipping that resolution.
            let Some(resolved) = resolve_board_command(model, intent) else {
                return Ok(IntentOutcome::None);
            };
            return apply_intent(domain, model, resolved, snapshot);
        }
        BoardIntent::Quit => return Ok(IntentOutcome::Quit),
        other => other,
    };
    macro_rules! dispatch {
        ($call:expr) => {
            match $call? {
                ArmResult::Handled(outcome) => return Ok(outcome),
                ArmResult::Fallthrough => {
                    model.sync_from_domain(domain);
                    return Ok(IntentOutcome::Persist);
                }
                ArmResult::Unhandled(next) => next,
            }
        };
    }
    intent = dispatch!(quick_add::apply_quick_add(domain, model, intent, snapshot));
    intent = dispatch!(form::apply_form_focus(model, intent));
    intent = dispatch!(navigation::apply_list_navigation(domain, model, intent));
    intent = dispatch!(cards::apply_block_and_reply(domain, model, intent));
    intent = dispatch!(form::apply_form_edit(domain, model, intent, snapshot));
    intent = dispatch!(pickers::apply_project_picker(
        domain, model, intent, snapshot
    ));
    intent = dispatch!(pickers::apply_list_pickers(domain, model, intent, snapshot));
    intent = dispatch!(search::apply_search(model, intent));
    intent = dispatch!(navigation::apply_groups_and_rows(model, intent));
    intent = dispatch!(cards::apply_cards_and_steps(domain, model, intent));
    intent = dispatch!(navigation::apply_stage_and_help(domain, model, intent));
    let _ = dispatch!(verbs::apply_verbs(domain, model, intent));

    model.sync_from_domain(domain);
    Ok(IntentOutcome::Persist)
}

/// The row double-click window: a second click on the same row within it opens the page.
pub const ROW_DOUBLE_CLICK_WINDOW: std::time::Duration = std::time::Duration::from_millis(400);
