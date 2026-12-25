//! This machine, through its [`DispatchHost`].

use std::path::Path;

use crate::agents::MergeMethod;
use crate::domain::{AgentHost, Dispatch};
use crate::git_base::ResolvedBase;

use super::super::{
    claim::{leftover, LaunchClaim, LaunchNote, Leftover},
    cleanup::{clean_here, inspect_here},
    launch::{leave_for_next, undo_here, Created, LaunchUndo},
    naming::workspace_label,
    pr::{merge_here, probe_here, PrProbeResult},
    reply::deliver_here,
    CleanupError, CleanupPlanRow, CleanupPreview, CleanupResult, Delivery, DispatchError,
    DispatchHost, FoundAgent, HostKind, Launched, LeftBehind, MergeError, MergeOutcome, MergeRow,
    RootPaneError,
};
use super::{AgentMessage, Branches, ClaimedLaunch, EnvironmentExecutor, FoundLaunch, LaunchQuery};

pub struct LocalExecutor<'h, H> {
    host: &'h mut H,
    kind: HostKind,
}

impl<'h, H: DispatchHost> LocalExecutor<'h, H> {
    pub fn new(host: &'h mut H, kind: HostKind) -> Self {
        Self { host, kind }
    }

    /// Claim the task of `query`, with the note its launch left. A request that is over launches
    /// nothing any more, yet its note says what it left until that is recorded or taken back.
    fn journal(&mut self, query: &LaunchQuery) -> Result<Journal, DispatchError> {
        let (claim, note) = self.host.claim_launch(query.task)?;
        let over = self
            .host
            .operation_over(query.operation_id)
            .map_err(DispatchError::Host)?;
        let asked = Some(query.operation_id);
        let note = note.filter(|note| note.record.operation_id == asked);
        Ok(match (over, note) {
            (Some(Some(record)), _) => Journal::Recorded(record),
            (_, Some(note)) => Journal::Interrupted(claim, Box::new(note)),
            // Never begun here, given up for a later one, or taken back.
            (_, None) => Journal::Nothing(claim),
        })
    }

    /// No launch for `query` can happen any more, however late the request for one comes.
    fn close_operation(
        &mut self,
        query: &LaunchQuery,
        launched: Option<&Dispatch>,
    ) -> Result<(), DispatchError> {
        self.host
            .end_operation(query.operation_id, launched)
            .map_err(DispatchError::Host)
    }

    /// [`EnvironmentExecutor::undo_launch`] for a launch whose claim this process holds. Its
    /// agent `may_run`, unless the launch is known to have stopped before that.
    pub(super) fn take_back(
        &mut self,
        query: &LaunchQuery,
        launched: &Launched,
        may_run: bool,
    ) -> Result<Option<LeftBehind>, DispatchError> {
        let Launched {
            record,
            undo,
            claim,
            ..
        } = launched;
        let left = match undo.created {
            // Typed into a pane that was there before: there is nothing to close it with.
            Created::Nothing if may_run => Some(LeftBehind {
                what: format!(
                    "the agent relaunched in {} {}",
                    AgentHost::noun_of(&record.session),
                    record.session
                ),
                worktree: false,
                workspace_open: true,
            }),
            _ => undo_here(self.host, record, undo),
        };
        // An agent that may still run stays findable by its request.
        if !(may_run && left.as_ref().is_some_and(|left| left.workspace_open)) {
            self.close_operation(query, None)?;
        }
        leave_for_next(claim, undo, left.as_ref(), may_run).map_err(DispatchError::Host)?;
        Ok(left)
    }
}

/// What this machine knows of a launch request.
enum Journal {
    /// The board has it on record.
    Recorded(Dispatch),
    Nothing(LaunchClaim),
    Interrupted(LaunchClaim, Box<LaunchNote>),
}

/// How to take back what `note`'s launch made.
fn undo_of(note: &LaunchNote) -> LaunchUndo {
    note.undo.clone().unwrap_or_else(|| LaunchUndo {
        project: note.project.clone(),
        // Stopped while it made its worktree. A branch from an earlier dispatch stays.
        created: Created::Worktree {
            branch_from: match note.replaces {
                None => note.record.base_commit.clone(),
                Some(_) => None,
            },
        },
        resumed: false,
    })
}

/// How to take back what `note`'s launch made when no agent ran in it. A worktree that no dispatch
/// has on record goes, also when an even earlier launch made it.
pub(super) fn undo_without_agent(note: &LaunchNote) -> LaunchUndo {
    match &note.replaces {
        Some(replaced) if !replaced.cleaned => undo_of(note),
        replaced => LaunchUndo {
            project: note.project.clone(),
            created: Created::Worktree {
                // A branch from an earlier dispatch stays.
                branch_from: match replaced {
                    None => note.record.base_commit.clone(),
                    Some(_) => None,
                },
            },
            resumed: false,
        },
    }
}

impl<H: DispatchHost> EnvironmentExecutor for LocalExecutor<'_, H> {
    fn ready(
        &mut self,
        project: &Path,
        wanted: Option<AgentHost>,
    ) -> Result<AgentHost, DispatchError> {
        let host = self.kind.agent_host().ok_or(DispatchError::NoHost)?;
        if wanted.is_some_and(|wanted| wanted != host) {
            return Err(DispatchError::OtherHost(host));
        }
        match self.host.is_git_repo(project) {
            Ok(true) => Ok(host),
            _ => Err(DispatchError::NeedsGitProject),
        }
    }

    fn branches(&mut self, project: &Path) -> Result<Branches, String> {
        let (names, warning) = crate::git_base::list_branches_with_warning(project)?;
        Ok(Branches {
            names,
            default: crate::git_base::default_branch_name(project),
            warning,
        })
    }

    fn resolve_base(
        &mut self,
        project: &Path,
        explicit: Option<&str>,
    ) -> Result<ResolvedBase, String> {
        self.host.resolve_base_cached(project, explicit)
    }

    fn validate_base(&mut self, project: &Path, base: &str) -> Result<(), String> {
        crate::git_base::validate_branch_fresh(project, base)
    }

    fn find_agent(
        &mut self,
        record: &Dispatch,
        agent: Option<&str>,
    ) -> Result<FoundAgent, RootPaneError> {
        self.host.find_agent(&record.session, agent)
    }

    fn deliver(&mut self, message: &AgentMessage) -> Delivery {
        deliver_here(message, self.host)
    }

    fn launch(&mut self, launch: ClaimedLaunch<'_>) -> Result<Launched, DispatchError> {
        super::super::launch::launch_here(launch, self.host)
    }

    fn lookup_launch(&mut self, query: &LaunchQuery) -> Result<FoundLaunch, DispatchError> {
        let (claim, note) = match self.journal(query)? {
            Journal::Recorded(record) => {
                return Ok(FoundLaunch::Launched(Box::new(Launched {
                    undo: LaunchUndo::nothing(Path::new(&record.worktree)),
                    record,
                    naming: None,
                    warning: None,
                    claim: LaunchClaim::default(),
                })))
            }
            Journal::Nothing(_claim) => {
                self.close_operation(query, None)?;
                return Ok(FoundLaunch::Nothing);
            }
            Journal::Interrupted(claim, note) => (claim, note),
        };
        let label = workspace_label(query.number, &query.title);
        let left = leftover(&claim, &note, &label, self.host)?;
        let undo = undo_of(&note);
        let launched = |record, naming| {
            Box::new(Launched {
                record,
                undo,
                naming,
                warning: None,
                claim,
            })
        };
        // Its note stays in any case: a launch after this one goes on from what is there.
        Ok(match left {
            Leftover::Agent(record) => FoundLaunch::Launched(launched(record, note.naming)),
            Leftover::Worktree(record) => {
                self.close_operation(query, None)?;
                FoundLaunch::Worktree(launched(record, None))
            }
            Leftover::Nothing => {
                self.close_operation(query, None)?;
                FoundLaunch::Nothing
            }
        })
    }

    fn ack_launch(&mut self, query: &LaunchQuery) -> Result<(), DispatchError> {
        if let Journal::Interrupted(claim, note) = self.journal(query)? {
            self.close_operation(query, Some(&note.record))?;
            claim.clear();
        }
        Ok(())
    }

    fn undo_launch(&mut self, query: &LaunchQuery) -> Result<Option<LeftBehind>, DispatchError> {
        let (claim, note) = match self.journal(query)? {
            Journal::Recorded(record) => {
                return Err(DispatchError::Host(format!(
                    "the launch in {} is recorded already",
                    record.worktree
                )))
            }
            Journal::Nothing(_claim) => {
                self.close_operation(query, None)?;
                return Ok(None);
            }
            Journal::Interrupted(claim, note) => (claim, note),
        };
        let label = workspace_label(query.number, &query.title);
        let (record, may_run) = match leftover(&claim, &note, &label, self.host)? {
            Leftover::Agent(record) => (record, true),
            Leftover::Worktree(record) => (record, false),
            Leftover::Nothing => {
                self.close_operation(query, None)?;
                claim.clear();
                return Ok(None);
            }
        };
        self.host
            .adopt_launch(&record.session, &note.project, Path::new(&record.worktree));
        let launched = Launched {
            record,
            undo: match may_run {
                true => undo_of(&note),
                false => undo_without_agent(&note),
            },
            naming: None,
            warning: None,
            claim,
        };
        self.take_back(query, &launched, may_run)
    }

    fn inspect_cleanup(&mut self, plan: &CleanupPlanRow) -> Result<CleanupPreview, CleanupError> {
        inspect_here(plan, self.kind, self.host)
    }

    fn clean(&mut self, plan: &CleanupPlanRow) -> Result<CleanupResult, CleanupError> {
        clean_here(plan, self.kind, self.host)
    }

    fn close_workspace(&mut self, record: &Dispatch, number: u64) -> Result<(), String> {
        self.host.close_task_workspace(&record.session, number)
    }

    fn probe_pr(&mut self, project: &Path, record: &Dispatch) -> PrProbeResult {
        probe_here(self.host, project, &record.branch)
    }

    fn merge_pr(
        &mut self,
        row: &MergeRow,
        method: MergeMethod,
    ) -> Result<MergeOutcome, MergeError> {
        merge_here(self.host, row, method)
    }
}
