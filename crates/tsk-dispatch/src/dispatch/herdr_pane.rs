//! An agent that runs in one pane of a Herdr workspace it shares (`placement = "split"`).
//!
//! Such a dispatch is recorded as `<workspace>/<pane>`. Herdr makes no worktree for it: git does, and
//! removes it again. Only the panes that carry the task's names are the task's. The workspace is
//! never closed for it, and a list of its panes without the agent's says that the agent is gone.

use std::path::{Path, PathBuf};

use serde_json::Value;

use crate::domain::{herdr_place, HERDR_PENDING_PREFIX};

use super::{
    review::is_review_of,
    rex::{self, Closing},
    system::herdr::{
        herdr_all_panes, herdr_close_pane, herdr_label_pane_with, herdr_pane_agent, herdr_pane_get,
        herdr_pane_list, herdr_split_right, HERDR_LABEL_TIMEOUT,
    },
    PaneAgent, RootPaneError, WorkspaceClosed,
};

/// Where in Herdr tsk runs.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct HerdrHere {
    /// `HERDR_WORKSPACE_ID`.
    pub workspace: Option<String>,
    /// `HERDR_PANE_ID`.
    pub pane: Option<String>,
}

impl HerdrHere {
    /// The workspace and pane that another pane can open beside.
    pub(super) fn place(&self) -> Option<(&str, &str)> {
        self.workspace.as_deref().zip(self.pane.as_deref())
    }
}

/// The provisional id of the pane for `worktree`, until it opens.
pub(super) fn pending_id(worktree: &Path) -> String {
    format!("{HERDR_PENDING_PREFIX}{}", worktree.display())
}

/// Whether a recorded workspace id is one pane, open or still to open.
pub(super) fn names_pane(session: &str) -> bool {
    session.starts_with(HERDR_PENDING_PREFIX) || recorded(session).is_some()
}

/// The workspace and pane that `session` names.
pub(super) fn recorded(session: &str) -> Option<(&str, &str)> {
    let (workspace, pane) = herdr_place(session).filter(|_| !rex::is_session_id(session))?;
    Some((workspace, pane?))
}

/// What a dispatch recorded as `session` is recorded as once its agent runs in `pane`.
pub(super) fn record_id(session: &str, pane: &str) -> String {
    match recorded(session) {
        Some((workspace, _)) => format!("{workspace}/{pane}"),
        None => session.to_string(),
    }
}

/// The workspace to list for `session`, which may be a plain one.
pub(super) fn workspace_of(session: &str) -> &str {
    recorded(session).map_or(session, |(workspace, _)| workspace)
}

/// One pane as Herdr describes it.
struct Pane {
    id: String,
    label: Option<String>,
    cwds: Vec<PathBuf>,
}

impl Pane {
    fn read(pane: &Value) -> Option<Self> {
        let id = pane.get("pane_id").and_then(Value::as_str);
        let id = id.filter(|id| !id.is_empty())?;
        Some(Self::with_id(id, pane))
    }

    fn with_id(id: &str, pane: &Value) -> Self {
        let text = |field: &str| {
            let text = pane.get(field).and_then(Value::as_str);
            text.filter(|text| !text.is_empty())
        };
        let cwds = [text("cwd"), text("foreground_cwd")];
        Self {
            id: id.to_string(),
            label: text("label").map(str::to_string),
            cwds: cwds.into_iter().flatten().map(PathBuf::from).collect(),
        }
    }

    fn runs_in(&self, worktree: &Path) -> bool {
        self.cwds.iter().any(|cwd| rex::is_in(cwd, worktree))
    }

    /// Whether Herdr says where it runs, and that is not `worktree`.
    fn runs_outside(&self, worktree: &Path) -> bool {
        !self.cwds.is_empty() && !self.runs_in(worktree)
    }

    /// The number of the task whose agent or reviewer its label names.
    fn task(&self) -> Option<&str> {
        let label = self.label.as_deref()?;
        rex::labelled_task(label)
    }

    fn is_review_of(&self, number: u64) -> bool {
        let label = self.label.as_deref();
        label.is_some_and(|label| is_review_of(label, number))
    }
}

/// Leave out of `list` what runs outside `worktree`: another board's task may have the same number.
pub(super) fn keep_panes_in(list: &mut Value, worktree: &Path) {
    keep_panes(list, |pane| pane.runs_in(worktree));
}

fn keep_panes(list: &mut Value, mut keep: impl FnMut(&Pane) -> bool) {
    let listed = list.pointer_mut("/result/panes");
    if let Some(listed) = listed.and_then(Value::as_array_mut) {
        listed.retain(|pane| Pane::read(pane).is_some_and(|pane| keep(&pane)));
    }
}

fn panes(list: &Value) -> Result<Vec<Pane>, String> {
    let listed = list.pointer("/result/panes").and_then(Value::as_array);
    let listed = listed.ok_or("herdr listed no panes")?;
    Ok(listed.iter().filter_map(Pane::read).collect())
}

/// The panes of `workspace`, none when there is no such workspace.
fn listed(program: &Path, workspace: &str) -> Result<Vec<Pane>, String> {
    match herdr_pane_list(program, workspace) {
        Ok(list) => panes(&list),
        Err(RootPaneError::WorkspaceGone(_)) => Ok(Vec::new()),
        Err(RootPaneError::Failed(reason)) => Err(reason),
    }
}

/// The ids of the panes in all workspaces.
pub(super) fn all_open(program: &Path) -> Result<Vec<String>, String> {
    let open = panes(&herdr_all_panes(program)?)?;
    Ok(open.into_iter().map(|pane| pane.id).collect())
}

/// The agent that a recorded pane is looked up for.
#[derive(Debug, Clone, Copy, Default)]
pub(super) struct Wanted<'a> {
    /// Its name, where it is known.
    pub agent: Option<&'a str>,
    /// Its task, where the name does not say.
    pub number: Option<u64>,
    /// Where it works. Without it, only the recorded pane itself can be found.
    pub worktree: Option<&'a Path>,
}

impl Wanted<'_> {
    /// Whether `name`, a pane's label or an agent's own, is that of the task's agent.
    fn is_named(&self, name: &str) -> bool {
        let number = self.number.map(|number| number.to_string());
        match self.agent.and_then(rex::agent_task).or(number.as_deref()) {
            Some(number) => rex::agent_task(name) == Some(number),
            None => rex::is_agent_label(name),
        }
    }

    fn labels(&self, pane: &Pane) -> bool {
        let label = pane.label.as_deref();
        label.is_some_and(|label| self.is_named(label))
    }

    /// Whether `pane` has the agent's name and runs in its worktree.
    fn labels_here(&self, pane: &Pane) -> bool {
        self.labels(pane) && self.worktree.is_some_and(|worktree| pane.runs_in(worktree))
    }
}

/// The pane of the agent recorded as `session`, with its label. [`RootPaneError::WorkspaceGone`] when
/// it is gone: the workspace is not the agent's, so the pane is all that counts.
pub(super) fn find(
    program: &Path,
    session: &str,
    wanted: Wanted<'_>,
) -> Result<(String, Option<String>), RootPaneError> {
    let gone = || RootPaneError::WorkspaceGone(format!("herdr pane {session} is gone"));
    let (workspace, recorded) = recorded(session).ok_or_else(gone)?;
    let panes = listed(program, workspace)?;
    let pane = agent_pane(program, &panes, recorded, wanted)?.ok_or_else(gone)?;
    Ok((pane.id.clone(), pane.label.clone()))
}

/// The recorded id of the pane that a launch stopped halfway left in the workspace tsk runs in: it
/// has the name of `agent` and waits in `worktree`.
pub(super) fn find_unrecorded(
    program: &Path,
    here: &HerdrHere,
    agent: &str,
    worktree: &Path,
) -> Result<Option<String>, String> {
    let Some((workspace, own)) = here.place() else {
        return Ok(None);
    };
    // The pane that tsk runs in may have moved since.
    let own = herdr_pane_get(program, own)?;
    let workspace = own
        .as_ref()
        .and_then(|pane| pane.get("workspace_id")?.as_str())
        .unwrap_or(workspace);
    let wanted = Wanted {
        agent: Some(agent),
        worktree: Some(worktree),
        ..Wanted::default()
    };
    let panes = listed(program, workspace)?;
    let left = panes.iter().find(|pane| wanted.labels_here(pane));
    Ok(left.map(|pane| format!("{workspace}/{}", pane.id)))
}

/// Herdr may give the id of a closed pane to another one, so the recorded id alone proves nothing: the
/// pane has a name of the task's agent, or the agent in it does. Two boards may both have a task of
/// that number, so under another id it has to work in the worktree too, and under the recorded one it
/// must not work elsewhere. Fails while the recorded pane may be the agent's all the same.
fn agent_pane<'a>(
    program: &Path,
    panes: &'a [Pane],
    recorded: &str,
    wanted: Wanted<'_>,
) -> Result<Option<&'a Pane>, String> {
    let labelled = panes
        .iter()
        .filter(|pane| {
            let elsewhere = wanted
                .worktree
                .is_some_and(|worktree| pane.runs_outside(worktree));
            wanted.labels(pane) && pane.id == recorded && !elsewhere || wanted.labels_here(pane)
        })
        .max_by_key(|pane| (pane.label.as_deref() == wanted.agent, pane.id == recorded));
    match panes.iter().find(|pane| pane.id == recorded) {
        Some(pane) if wanted.labels(pane) => Ok(labelled),
        Some(pane) => match runs_agent(program, pane, wanted)? {
            Some(true) => Ok(Some(pane)),
            Some(false) => Ok(labelled),
            None => Err(format!(
                "herdr pane {recorded} lost the name of its agent, which may still run there; \
                 give the pane its name back, or close it"
            )),
        },
        None if labelled.is_some() => Ok(labelled),
        None => refuse_moved(program, recorded, wanted).map(|()| None),
    }
}

/// Whether the agent runs in `pane`, whose label is not the agent's. `None` when nothing tells.
fn runs_agent(program: &Path, pane: &Pane, wanted: Wanted<'_>) -> Result<Option<bool>, String> {
    if pane.task().is_some() {
        return Ok(Some(false));
    }
    let outside = |worktree| pane.runs_outside(worktree);
    Ok(match herdr_pane_agent(program, &pane.id)? {
        PaneAgent::Present { name: Some(name) } if wanted.is_named(&name) => Some(true),
        PaneAgent::Present { name: Some(name) } if rex::is_agent_label(&name) => Some(false),
        PaneAgent::Absent if wanted.worktree.is_some_and(outside) => Some(false),
        PaneAgent::Present { .. } | PaneAgent::Absent => None,
    })
}

/// Refuse when the pane `recorded`, which its workspace does not list, is open in another one and may
/// be the agent's.
fn refuse_moved(program: &Path, recorded: &str, wanted: Wanted<'_>) -> Result<(), String> {
    let Some(found) = herdr_pane_get(program, recorded)? else {
        return Ok(());
    };
    let pane = Pane::with_id(recorded, &found);
    if !wanted.labels(&pane) && runs_agent(program, &pane, wanted)? == Some(false) {
        return Ok(());
    }
    Err(format!(
        "herdr pane {recorded} is in another workspace now, and its agent may still run there; move \
         it back, or close it"
    ))
}

/// Open a pane for `agent` in `worktree`, a shell that waits for the launch line, and name it: its
/// recorded id and the pane. It opens beside `last`, the one that a batch opened before it, while
/// that is open, else beside the pane that tsk runs in.
pub(super) fn open(
    program: &Path,
    here: &HerdrHere,
    last: Option<&str>,
    agent: &str,
    worktree: &Path,
) -> Result<(String, String), String> {
    let (_, own) = here
        .place()
        .ok_or("tsk does not know which Herdr pane it runs in")?;
    let beside = last.filter(|last| matches!(herdr_pane_get(program, last), Ok(Some(_))));
    let opened = open_beside(program, beside.unwrap_or(own), agent, worktree)?;
    Ok(recorded_as(opened))
}

/// The recorded id of the pane that [`open_beside`] gave, and the pane.
pub(super) fn recorded_as((workspace, pane): (String, String)) -> (String, String) {
    (format!("{workspace}/{pane}"), pane)
}

/// Open a pane named `label` in `worktree`, a shell, to the right of the pane `anchor`: its workspace and
/// its id.
pub(super) fn open_beside(
    program: &Path,
    anchor: &str,
    label: &str,
    worktree: &Path,
) -> Result<(String, String), String> {
    let (workspace, pane) = herdr_split_right(program, anchor, worktree, false)?;
    // Before anything runs there: the name is what finds the pane again.
    if let Err(error) = herdr_label_pane_with(program, &pane, label, HERDR_LABEL_TIMEOUT) {
        let _ = herdr_close_pane(program, &pane);
        return Err(error);
    }
    Ok((workspace, pane))
}

/// Whether the agent of task `number` recorded as `session`, or one of its reviewers, still has a pane.
pub(super) fn is_open(
    program: &Path,
    session: &str,
    number: Option<u64>,
    worktree: &Path,
) -> Result<bool, String> {
    let Some((workspace, recorded)) = recorded(session) else {
        return Ok(false);
    };
    let panes = listed(program, workspace)?;
    if number.is_some_and(|number| reviewers(&panes, number, worktree).next().is_some()) {
        return Ok(true);
    }
    let wanted = Wanted {
        number,
        worktree: Some(worktree),
        ..Wanted::default()
    };
    Ok(agent_pane(program, &panes, recorded, wanted)?.is_some())
}

fn reviewers<'a>(
    panes: &'a [Pane],
    number: u64,
    worktree: &'a Path,
) -> impl Iterator<Item = &'a Pane> {
    let ours = move |pane: &&Pane| pane.is_review_of(number) && pane.runs_in(worktree);
    panes.iter().filter(ours)
}

/// Close the pane recorded as `session`, any other that a launch of the task left in the worktree, and
/// the panes of the task's reviewers with a dispatch. Nothing else in the workspace closes.
pub(super) fn close(
    program: &Path,
    session: &str,
    (number, worktree): (u64, &Path),
    closing: Closing,
) -> Result<WorkspaceClosed, String> {
    let mut done = WorkspaceClosed::default();
    let Some((workspace, recorded)) = recorded(session) else {
        return Ok(done);
    };
    let panes = listed(program, workspace)?;
    let wanted = Wanted {
        number: Some(number),
        worktree: Some(worktree),
        ..Wanted::default()
    };
    let agent = agent_pane(program, &panes, recorded, wanted)?;
    // The agent's own goes last: tsk may run in it.
    let reviewers = reviewers(&panes, number, worktree).filter(|_| closing == Closing::Dispatch);
    let own = agent.map(|pane| pane.id.as_str());
    let left = panes.iter().filter(|pane| wanted.labels_here(pane));
    let left = left.filter(|pane| Some(pane.id.as_str()) != own);
    for pane in reviewers.chain(left).chain(agent) {
        done.closed |= close_pane(program, workspace, &pane.id)?;
    }
    Ok(done)
}

/// Close the panes of the reviewers of task `number` that outlived the pane recorded as `session`.
pub(super) fn close_reviewers(
    program: &Path,
    session: &str,
    (number, worktree): (u64, &Path),
) -> Result<(), String> {
    let Some((workspace, _)) = recorded(session) else {
        return Ok(());
    };
    let panes = listed(program, workspace)?;
    for pane in reviewers(&panes, number, worktree) {
        close_pane(program, workspace, &pane.id)?;
    }
    Ok(())
}

/// Close `pane`: `false` when it was gone by then.
fn close_pane(program: &Path, workspace: &str, pane: &str) -> Result<bool, String> {
    let Err(error) = herdr_close_pane(program, pane) else {
        return Ok(true);
    };
    let panes = listed(program, workspace)?;
    match panes.as_slice() {
        // Herdr closes a workspace with its last pane, and refuses while others are grouped under it.
        [last] if last.id == pane => Err(format!(
            "{error}; it is the last pane of herdr workspace {workspace}: open another one there, and \
             try again"
        )),
        panes if panes.iter().any(|open| open.id == pane) => Err(error),
        _ => Ok(false),
    }
}

/// Another task's agent that the board has on record as one pane of a workspace.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(super) struct Neighbour {
    /// Its task, as `T12`.
    pub task: String,
    pub pane: String,
    pub worktree: PathBuf,
}

/// Task `number`, which has a workspace of its own on `worktree`, and who else the board has there.
#[derive(Debug, Clone)]
pub(super) struct Shared<'a> {
    pub number: u64,
    pub worktree: &'a Path,
    pub neighbours: Vec<Neighbour>,
}

impl Shared<'_> {
    /// Whose `pane` is, when it is for another task: its label says so, or for one without such a label
    /// the board does. It may be an agent, a reviewer, or a board there.
    fn other(&self, pane: &Pane) -> Option<String> {
        if let Some(task) = pane.task() {
            // Another board may have a task of the same number.
            let is_other = task != self.number.to_string() || pane.runs_outside(self.worktree);
            return is_other.then(|| pane.label.clone())?;
        }
        let is_there = |neighbour: &&Neighbour| {
            neighbour.pane == pane.id
                || pane.runs_in(&neighbour.worktree) && !pane.runs_in(self.worktree)
        };
        let neighbour = self.neighbours.iter().find(is_there)?;
        Some(format!("{} in pane {}", neighbour.task, pane.id))
    }
}

/// Whether `workspace` holds a pane of another task than the one it is for.
pub(super) fn has_neighbours(
    program: &Path,
    workspace: &str,
    shared: &Shared<'_>,
) -> Result<bool, String> {
    let panes = listed(program, workspace)?;
    Ok(panes.iter().any(|pane| shared.other(pane).is_some()))
}

/// Leave the panes of other tasks out of `list`: the id of the first.
pub(super) fn drop_neighbours(list: &mut Value, shared: &Shared<'_>) -> Option<String> {
    let mut first = None;
    keep_panes(list, |pane| {
        let is_other = shared.other(pane).is_some();
        if is_other {
            first.get_or_insert_with(|| pane.id.clone());
        }
        !is_other
    });
    first
}

/// Close what is the task's in a workspace of its own that another task's panes share by now, and
/// leave the workspace: its named panes, and any other in its worktree but the one that tsk runs in.
/// `None`, with nothing closed, when no other task has a pane there. A launch that is taken back has
/// just opened one: when none is found, its agent may run in a pane that nothing ties to it.
pub(super) fn close_beside(
    program: &Path,
    here: &HerdrHere,
    workspace: &str,
    shared: &Shared<'_>,
    closing: Closing,
) -> Result<Option<WorkspaceClosed>, String> {
    let panes = listed(program, workspace)?;
    let others: Vec<_> = panes.iter().filter_map(|pane| shared.other(pane)).collect();
    if others.is_empty() {
        return Ok(None);
    }
    let mut done = WorkspaceClosed::default();
    for pane in panes.iter().filter(|pane| shared.other(pane).is_none()) {
        let runs_tsk = here.pane.as_deref() == Some(&pane.id);
        if pane.task().is_some() || pane.runs_in(shared.worktree) && !runs_tsk {
            done.closed |= close_pane(program, workspace, &pane.id)?;
        }
    }
    if closing == Closing::Launch && !done.closed {
        return Err(format!(
            "herdr workspace {workspace} holds {}, and tsk cannot tell which pane this launch opened; \
             close that pane yourself",
            others.join(", ")
        ));
    }
    done.left = Some(format!(
        "herdr workspace {workspace} stays open: it holds {}",
        others.join(", ")
    ));
    Ok(Some(done))
}
