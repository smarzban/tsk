//! Off-event-loop batch result slots, per-repository probe cache, and worker runners.

use std::path::{Path, PathBuf};

use crate::domain::{Dispatch, EnvId};
use crate::worker_hub::{WorkerEvent, WorkerWaker};

use super::{
    check::EligibleDispatch,
    cleanup::{CleanupError, CleanupPreview, WorkspaceCleanup},
    launch::{launch_bulk_job, Launched},
    reply::ReplyOutcome,
    DispatchError, DispatchHost,
};

/// A cleanup card's inspections running off the event loop, one slot per planned dispatch.
#[derive(Debug, Clone, Default)]
pub struct InspectionBatch(std::sync::Arc<std::sync::Mutex<InspectionSlots>>);

#[derive(Debug, Default)]
struct InspectionSlots {
    results: Vec<Option<Result<CleanupPreview, CleanupError>>>,
    waker: WorkerWaker,
}

impl InspectionBatch {
    pub fn new(plans: usize) -> Self {
        let batch = Self::default();
        batch.slots().results = vec![None; plans];
        batch
    }

    fn slots(&self) -> std::sync::MutexGuard<'_, InspectionSlots> {
        self.0
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
    }

    /// Wake the board through `waker` whenever an inspection lands.
    pub fn wake_with(&self, waker: WorkerWaker) {
        self.slots().waker = waker;
    }

    pub fn land(&self, index: usize, result: Result<CleanupPreview, CleanupError>) {
        let waker = {
            let mut slots = self.slots();
            if let Some(slot) = slots.results.get_mut(index) {
                *slot = Some(result);
            }
            slots.waker.clone()
        };
        waker.wake(WorkerEvent::CleanupInspected);
    }

    /// Every inspection, in plan order, once all have landed.
    pub fn results(&self) -> Option<Vec<Result<CleanupPreview, CleanupError>>> {
        self.slots().results.iter().cloned().collect()
    }
}

/// Deliveries running off the event loop, each landing as it is sent.
#[derive(Debug, Clone, Default)]
pub struct ReplyBatch(std::sync::Arc<std::sync::Mutex<ReplyBatchState>>);

#[derive(Debug, Default)]
struct ReplyBatchState {
    /// Deliveries not landed yet.
    running: usize,
    landed: Vec<ReplyOutcome>,
}

impl ReplyBatch {
    pub fn new(jobs: usize) -> Self {
        let batch = Self::default();
        batch.state().running = jobs;
        batch
    }

    fn state(&self) -> std::sync::MutexGuard<'_, ReplyBatchState> {
        self.0
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
    }

    /// One delivery ran. `None` when it had nothing to send.
    pub fn land(&self, outcome: Option<ReplyOutcome>) {
        let mut state = self.state();
        state.running = state.running.saturating_sub(1);
        state.landed.extend(outcome);
    }

    /// The outcomes landed since the last take, in the order they landed, and whether they are
    /// the last.
    pub fn take_landed(&self) -> (Vec<ReplyOutcome>, bool) {
        let mut state = self.state();
        (std::mem::take(&mut state.landed), state.running == 0)
    }
}

/// The workspaces that gone worktrees left open, closing off the event loop. What became of each
/// lands at once, in the order they were given.
#[derive(Debug, Clone, Default)]
pub struct CloseJob(std::sync::Arc<std::sync::Mutex<Option<Vec<ClosedWorkspace>>>>);

/// What became of a workspace, and why it stayed open.
pub type ClosedWorkspace = (WorkspaceCleanup, Option<String>);

impl PartialEq for CloseJob {
    fn eq(&self, other: &Self) -> bool {
        std::sync::Arc::ptr_eq(&self.0, &other.0)
    }
}

impl Eq for CloseJob {}

impl CloseJob {
    fn landed(&self) -> std::sync::MutexGuard<'_, Option<Vec<ClosedWorkspace>>> {
        self.0
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
    }

    pub fn finish(&self, closed: Vec<ClosedWorkspace>) {
        *self.landed() = Some(closed);
    }

    /// What became of them, once.
    pub fn take(&self) -> Option<Vec<ClosedWorkspace>> {
        self.landed().take()
    }
}

/// The outcomes of a bulk launch, landing in launch order while the launches run.
#[derive(Debug, Clone)]
pub struct LaunchBatch(std::sync::Arc<std::sync::Mutex<LaunchBatchState>>);

type LandedLaunch = (EligibleDispatch, Result<Launched, DispatchError>);

#[derive(Debug, Default)]
struct LaunchBatchState {
    total: usize,
    landed: std::collections::VecDeque<LandedLaunch>,
    taken: usize,
}

impl LaunchBatch {
    pub fn new(total: usize) -> Self {
        Self(std::sync::Arc::new(std::sync::Mutex::new(
            LaunchBatchState {
                total,
                ..LaunchBatchState::default()
            },
        )))
    }

    fn state(&self) -> std::sync::MutexGuard<'_, LaunchBatchState> {
        self.0
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
    }

    pub fn land(&self, job: EligibleDispatch, outcome: Result<Launched, DispatchError>) {
        self.state().landed.push_back((job, outcome));
    }

    /// Every outcome landed since the last take, oldest first.
    pub fn take_landed(&self) -> Vec<LandedLaunch> {
        let mut state = self.state();
        let landed = state.landed.drain(..).collect::<Vec<_>>();
        state.taken += landed.len();
        landed
    }

    /// Outcomes already handed to the board.
    pub fn taken(&self) -> usize {
        self.state().taken
    }

    /// Every launch has landed, taken or not: a host that launches inline.
    pub fn all_landed(&self) -> bool {
        let state = self.state();
        state.taken + state.landed.len() >= state.total
    }

    /// Every launch has landed and been taken.
    pub fn finished(&self) -> bool {
        let state = self.state();
        state.taken >= state.total && state.landed.is_empty()
    }
}

/// What one batch dispatch or bulk cleanup learns of a repository once and reuses for every
/// task in it: whether it is a git repository, whether it has a remote, the base a dispatch
/// starts from, and whether a recorded base ref exists. Nothing the batch itself changes
/// (worktree and branch listings, host workspaces) and nothing that guards work against loss
/// (a worktree's status, a branch's tip, whether it is checked out) is kept: those are read
/// fresh every time. A failed probe is not kept either, except `has_remote`, which caches its
/// conservative `false` fallback so every task in the batch sees one answer without repeating a
/// failing or timed-out Git check.
#[derive(Debug, Clone, Default)]
pub struct RepoProbeCache(std::sync::Arc<std::sync::Mutex<RepoProbes>>);

#[derive(Debug, Default)]
struct RepoProbes {
    git_repos: std::collections::HashMap<PathBuf, bool>,
    remotes: std::collections::HashMap<PathBuf, bool>,
    bases: std::collections::HashMap<(PathBuf, Option<String>), crate::git_base::ResolvedBase>,
    base_refs: std::collections::HashMap<(PathBuf, String), bool>,
}

impl RepoProbeCache {
    /// The cached answer `slot` picks, else `probe`'s, kept when it succeeds. The lock is not
    /// held while `probe` runs, so repositories probe in parallel; two tasks of one repository
    /// never do, since one worker runs them in order.
    fn cached<K, V: Clone>(
        &self,
        slot: impl Fn(&mut RepoProbes) -> &mut std::collections::HashMap<K, V>,
        key: K,
        probe: impl FnOnce() -> Result<V, String>,
    ) -> Result<V, String>
    where
        K: std::hash::Hash + Eq,
    {
        let lock = || {
            self.0
                .lock()
                .unwrap_or_else(|poisoned| poisoned.into_inner())
        };
        if let Some(known) = slot(&mut lock()).get(&key) {
            return Ok(known.clone());
        }
        let answer = probe()?;
        slot(&mut lock()).insert(key, answer.clone());
        Ok(answer)
    }

    pub(super) fn git_repo(
        &self,
        project: &Path,
        probe: impl FnOnce() -> Result<bool, String>,
    ) -> Result<bool, String> {
        self.cached(|probes| &mut probes.git_repos, project.to_path_buf(), probe)
    }

    pub(super) fn has_remote(&self, project: &Path, probe: impl FnOnce() -> bool) -> bool {
        self.cached(
            |probes| &mut probes.remotes,
            project.to_path_buf(),
            || Ok(probe()),
        )
        .unwrap_or_default()
    }

    pub(super) fn base(
        &self,
        project: &Path,
        explicit: Option<&str>,
        probe: impl FnOnce() -> Result<crate::git_base::ResolvedBase, String>,
    ) -> Result<crate::git_base::ResolvedBase, String> {
        let key = (project.to_path_buf(), explicit.map(str::to_string));
        self.cached(|probes| &mut probes.bases, key, probe)
    }

    pub(super) fn base_ref(
        &self,
        project: &Path,
        base_ref: &str,
        probe: impl FnOnce() -> Result<bool, String>,
    ) -> Result<bool, String> {
        let key = (project.to_path_buf(), base_ref.to_string());
        self.cached(|probes| &mut probes.base_refs, key, probe)
    }
}

/// A repository, on the machine it is on.
#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord)]
pub(in crate::dispatch) struct Repository {
    /// The joined machine, `None` for this one.
    pub(in crate::dispatch) env: Option<EnvId>,
    pub(in crate::dispatch) path: PathBuf,
}

impl Repository {
    pub(in crate::dispatch) fn of_record(path: &Path, record: &Dispatch) -> Self {
        Self {
            env: record.env.clone(),
            path: path.to_path_buf(),
        }
    }
}

/// `items` by the machine `env` names, each group in the order given.
pub(in crate::dispatch) fn per_machine<T>(
    items: Vec<T>,
    env: impl Fn(&T) -> Option<EnvId>,
) -> Vec<Vec<T>> {
    let mut machines: Vec<(Option<EnvId>, Vec<T>)> = Vec::new();
    for item in items {
        let env = env(&item);
        match machines.iter_mut().find(|(known, _)| *known == env) {
            Some((_, group)) => group.push(item),
            None => machines.push((env, vec![item])),
        }
    }
    machines.into_iter().map(|(_, group)| group).collect()
}

/// Most repositories one batch works in at once, on each machine.
pub(in crate::dispatch) const BATCH_WORKERS: usize = 4;

/// [`per_repository_here`] for the items of each machine, all machines at once: one that is slow
/// to answer holds up only its own.
pub(in crate::dispatch) fn per_repository<T, H>(
    items: Vec<T>,
    project: impl Fn(&T) -> Repository + Sync,
    host: &H,
    work: impl Fn(T, &mut H) + Sync,
) where
    T: Send,
    H: Clone + Send + Sync,
{
    let mut machines = per_machine(items, |item| project(item).env);
    let last = machines.pop();
    let (project, work) = (&project, &work);
    std::thread::scope(|scope| {
        for items in machines {
            // A thread the system refuses runs its items here instead.
            let items = std::sync::Arc::new(std::sync::Mutex::new(items));
            let theirs = std::sync::Arc::clone(&items);
            let run = move || {
                let items = std::mem::take(
                    &mut *theirs
                        .lock()
                        .unwrap_or_else(|poisoned| poisoned.into_inner()),
                );
                per_repository_here(items, project, host, work);
            };
            if std::thread::Builder::new()
                .spawn_scoped(scope, run)
                .is_err()
            {
                let items = std::mem::take(
                    &mut *items
                        .lock()
                        .unwrap_or_else(|poisoned| poisoned.into_inner()),
                );
                per_repository_here(items, project, host, work);
            }
        }
        per_repository_here(last.unwrap_or_default(), project, host, work);
    });
}

/// Run `work` on every item, grouped by the repository `project` names: each group in order
/// on one thread, distinct repositories on up to [`BATCH_WORKERS`] threads at once, each with
/// its own clone of `host`, the calling thread among them. Git locks a repository's worktree
/// list and refs, so its tasks never run side by side. Items of one repository run in order on
/// the calling thread. `work` catches its own panics: a panicking thread would stop its whole
/// group.
fn per_repository_here<T, H>(
    items: Vec<T>,
    project: impl Fn(&T) -> Repository,
    host: &H,
    work: impl Fn(T, &mut H) + Sync,
) where
    T: Send,
    H: Clone + Send + Sync,
{
    let mut groups: Vec<(PathBuf, Vec<T>)> = Vec::new();
    let mut paths: Vec<(Repository, PathBuf)> = Vec::new();
    let distinct = {
        let mut seen = items.iter().map(&project).collect::<Vec<_>>();
        seen.sort();
        seen.dedup();
        seen.len()
    };
    for item in items {
        let path = project(&item);
        // One project path needs no lookup: everything is one group.
        let key = if distinct <= 1 {
            PathBuf::new()
        } else if let Some((_, key)) = paths.iter().find(|(known, _)| *known == path) {
            key.clone()
        } else {
            let key = repository_key(&path);
            paths.push((path, key.clone()));
            key
        };
        match groups.iter_mut().find(|(known, _)| *known == key) {
            Some((_, group)) => group.push(item),
            None => groups.push((key, vec![item])),
        }
    }
    if groups.len() <= 1 {
        let mut host = host.clone();
        for item in groups.into_iter().flat_map(|(_, group)| group) {
            work(item, &mut host);
        }
        return;
    }
    let workers = BATCH_WORKERS.min(groups.len());
    let queue = std::sync::Mutex::new(
        groups
            .into_iter()
            .map(|(_, group)| group)
            .collect::<std::collections::VecDeque<_>>(),
    );
    let drain = || {
        let mut host = host.clone();
        loop {
            let next = queue
                .lock()
                .unwrap_or_else(|poisoned| poisoned.into_inner())
                .pop_front();
            let Some(group) = next else {
                break;
            };
            for item in group {
                work(item, &mut host);
            }
        }
    };
    // The calling thread is one of the workers, so a thread the system refuses only means
    // fewer at once: every item still runs.
    std::thread::scope(|scope| {
        for _ in 1..workers {
            if std::thread::Builder::new()
                .spawn_scoped(scope, drain)
                .is_err()
            {
                break;
            }
        }
        drain();
    });
}

/// The repository a project path belongs to: git's common directory, which every worktree of
/// one repository shares, so two project paths in one repository never run side by side. A
/// path git cannot answer for is its own repository.
///
/// One on another machine is its own: this disk says nothing about it.
fn repository_key(repository: &Repository) -> PathBuf {
    let project = repository.path.as_path();
    if repository.env.is_some() {
        return project.to_path_buf();
    }
    let common = crate::git_base::git_process_output(project, &["rev-parse", "--git-common-dir"])
        .ok()
        .filter(|output| output.status.success())
        .map(|output| String::from_utf8_lossy(&output.stdout).trim().to_string())
        .filter(|common| !common.is_empty());
    let path = match common {
        Some(common) => project.join(common),
        None => project.to_path_buf(),
    };
    path.canonicalize().unwrap_or(path)
}

/// Run `jobs` in order on one new thread with the host `make_host` builds there, landing each
/// outcome on the returned batch. Launches in one repository then share its fetch window. A
/// panicking launch still lands, as a failure, or the board would wait on it forever.
pub fn spawn_launches<H: DispatchHost>(
    jobs: Vec<EligibleDispatch>,
    make_host: impl FnOnce() -> H + Send + 'static,
) -> LaunchBatch {
    let batch = LaunchBatch::new(jobs.len());
    let landing = batch.clone();
    std::thread::spawn(move || {
        let mut host = make_host();
        for job in jobs {
            let outcome = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
                launch_bulk_job(&job, &mut host)
            }))
            .unwrap_or_else(|_| Err(DispatchError::Host("launch failed unexpectedly".into())));
            landing.land(job, outcome);
        }
    });
    batch
}

/// Which of a bulk card's repositories are git repositories, filled in off the event loop.
#[derive(Debug, Clone, Default)]
pub struct GitChecks(
    std::sync::Arc<std::sync::Mutex<Option<std::collections::HashMap<PathBuf, bool>>>>,
);

impl PartialEq for GitChecks {
    fn eq(&self, other: &Self) -> bool {
        std::sync::Arc::ptr_eq(&self.0, &other.0)
    }
}

impl Eq for GitChecks {}

impl GitChecks {
    pub fn finish(&self, results: std::collections::HashMap<PathBuf, bool>) {
        *self
            .0
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner()) = Some(results);
    }

    /// The results once every repository was checked.
    pub fn take(&self) -> Option<std::collections::HashMap<PathBuf, bool>> {
        self.0
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .take()
    }
}

pub(super) fn check_git_projects(
    projects: Vec<PathBuf>,
    host: &mut impl super::caps::GitBackend,
) -> std::collections::HashMap<PathBuf, bool> {
    projects
        .into_iter()
        .map(|project| {
            #[cfg(any(test, feature = "test-support"))]
            thread_probe::record(&project);
            let git = host.is_git_repo(&project) == Ok(true);
            (project, git)
        })
        .collect()
}

/// Which thread ran each bulk git check and launch, by project path, so tests can prove the
/// system host's work leaves the board thread.
#[cfg(any(test, feature = "test-support"))]
pub mod thread_probe {
    use std::path::{Path, PathBuf};
    use std::sync::Mutex;
    use std::thread::ThreadId;

    static RUNS: Mutex<Vec<(PathBuf, ThreadId)>> = Mutex::new(Vec::new());

    pub fn record(project: &Path) {
        RUNS.lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .push((project.to_path_buf(), std::thread::current().id()));
    }

    /// The threads that ran work for `project` (read by the bulk dispatch tests).
    pub fn threads(project: &Path) -> Vec<ThreadId> {
        RUNS.lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .iter()
            .filter(|(path, _)| path == project)
            .map(|(_, thread)| *thread)
            .collect()
    }
}
