//! Thread-spawning `begin_*` implementations on [`SystemDispatchHost`].

use std::path::{Path, PathBuf};

use crate::agents::MergeMethod;
use crate::domain::Dispatch;
use crate::worker_hub::WorkerEvent;

use super::super::{
    batch::{
        check_git_projects, per_machine, per_repository, CloseJob, GitChecks, InspectionBatch,
        LaunchBatch, ReplyBatch, Repository,
    },
    check::EligibleDispatch,
    cleanup::{
        close_orphaned_workspace, inspect_planned, run_cleanup_row, CleanupError, CleanupJob,
        CleanupPlanRow, MergeCheck, MergeVerdict, WorkspaceCleanup,
    },
    focus::{focus_agent_with_host, FocusError, FocusJob, FocusRequest},
    launch::launch_bulk_job,
    pr,
    reply::{run_reply_job, ReplyJob},
    review::{launch_reviewer_with_host, ReviewLaunchError, ReviewLaunchJob, ReviewLaunchRequest},
    DispatchError, HostKind, MergeRow, PrLookupError, PrProbe,
};
use super::git::merge_verdict;
use super::SystemDispatchHost;

impl SystemDispatchHost {
    pub(super) fn begin_merge_check_impl(
        &mut self,
        project: &Path,
        dispatch: &Dispatch,
    ) -> Option<MergeCheck> {
        // The inspection of a dispatch on another machine fetches there itself.
        if dispatch.env.is_some() {
            return None;
        }
        let remote = dispatch.base_remote.clone()?;
        if crate::git_base::fetch_is_fresh(project, &remote) {
            return None;
        }
        let check = MergeCheck::default();
        let job = check.clone();
        let (project, dispatch) = (project.to_path_buf(), dispatch.clone());
        let waker = self.waker.clone();
        std::thread::spawn(move || {
            let fetched = crate::git_base::fetch_remote(&project, &remote);
            let failure = fetched.err().map(|reason| (remote, reason));
            job.complete(match merge_verdict(&project, &dispatch, failure, None) {
                Ok(verdict) => verdict,
                Err(reason) => MergeVerdict {
                    branch_merged: false,
                    base_available: false,
                    warning: Some(reason),
                    confirmed: false,
                    unreachable_remote: None,
                },
            });
            waker.wake(WorkerEvent::MergeCheck);
        });
        Some(check)
    }

    pub(super) fn begin_pr_probe_impl(&mut self, project: &Path, record: &Dispatch) -> PrProbe {
        let probe = PrProbe::default();
        if record.env.is_none() && !pr::gh_available(&self.gh) {
            // Landed before the card paints: without gh it shows no pull-request line at all.
            probe.complete(pr::PrProbeResult {
                lookup: Err(PrLookupError::Missing),
                tip: None,
            });
            return probe;
        }
        let (job, mut host) = (probe.clone(), self.for_worker());
        let (project, record) = (project.to_path_buf(), record.clone());
        std::thread::spawn(move || {
            job.complete(pr::probe(&mut host, &project, &record));
            host.waker.wake(WorkerEvent::PullRequest);
        });
        probe
    }

    pub(super) fn begin_merges_impl(
        &mut self,
        job: pr::MergeJob,
        rows: Vec<MergeRow>,
        method: MergeMethod,
    ) {
        let mut host = self.for_worker();
        job.wake_with(self.waker.clone());
        std::thread::spawn(move || pr::run_merge_job(&job, &rows, method, &mut host));
    }

    pub(super) fn begin_cleanup_impl(
        &mut self,
        job: CleanupJob,
        plan: Vec<CleanupPlanRow>,
        host_kind: HostKind,
    ) {
        let host = self.for_batch();
        job.wake_with(self.waker.clone());
        std::thread::spawn(move || {
            let rows = (0..plan.len()).collect::<Vec<_>>();
            let _ = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
                per_repository(
                    rows,
                    |index| Repository::of_record(&plan[*index].project, &plan[*index].record),
                    &host,
                    |index, host| {
                        let row = &plan[index];
                        let ran = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
                            run_cleanup_row(&job, index, row, host_kind, host)
                        }));
                        if ran.is_err() {
                            job.finish(
                                index,
                                Err(CleanupError::Host("cleanup failed unexpectedly".into())),
                            );
                        }
                    },
                );
            }));
            job.settle();
        });
    }

    pub(super) fn begin_launches_impl(&mut self, jobs: Vec<EligibleDispatch>) -> LaunchBatch {
        let host = self.for_batch();
        let batch = LaunchBatch::new(jobs.len());
        let landing = batch.clone();
        let waker = self.waker.clone();
        std::thread::spawn(move || {
            per_repository(
                jobs,
                |job| Repository {
                    env: job.env().cloned(),
                    path: job.project.clone(),
                },
                &host,
                |job, host| {
                    let outcome = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
                        launch_bulk_job(&job, host)
                    }))
                    .unwrap_or_else(|_| {
                        Err(DispatchError::Host("launch failed unexpectedly".into()))
                    });
                    landing.land(job, outcome);
                    waker.wake(WorkerEvent::Launch);
                },
            );
        });
        batch
    }

    pub(super) fn begin_git_checks_impl(&mut self, projects: Vec<PathBuf>) -> GitChecks {
        let checks = GitChecks::default();
        let finishing = checks.clone();
        let mut host = self.clone();
        std::thread::spawn(move || {
            finishing.finish(check_git_projects(projects, &mut host));
            host.waker.wake(WorkerEvent::DispatchChecks);
        });
        checks
    }

    pub(super) fn begin_cleanup_inspections_impl(
        &mut self,
        plans: Vec<CleanupPlanRow>,
        host_kind: HostKind,
    ) -> InspectionBatch {
        let host = self.for_batch();
        let batch = InspectionBatch::new(plans.len());
        batch.wake_with(self.waker.clone());
        let landing = batch.clone();
        std::thread::spawn(move || {
            per_repository(
                plans.into_iter().enumerate().collect(),
                |(_, plan)| Repository::of_record(&plan.project, &plan.record),
                &host,
                |(index, plan), host| {
                    // A panicking inspection still lands, or the card would wait on it forever.
                    let result = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
                        inspect_planned(&plan, host_kind, host)
                    }))
                    .unwrap_or_else(|_| {
                        Err(CleanupError::Host("inspection failed unexpectedly".into()))
                    });
                    landing.land(index, result);
                },
            );
        });
        batch
    }

    pub(super) fn begin_workspace_closes_impl(
        &mut self,
        workspaces: Vec<(Dispatch, u64)>,
    ) -> CloseJob {
        let job = CloseJob::default();
        let finishing = job.clone();
        let mut host = self.for_worker();
        std::thread::spawn(move || {
            let mut closed = Vec::new();
            for (record, number) in &workspaces {
                // A panicking close still lands, or quit would wait on it.
                let one = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
                    close_orphaned_workspace(&mut host, record, *number)
                }));
                closed.push(one.unwrap_or_else(|_| {
                    let why = format!("could not close {}", record.session);
                    (WorkspaceCleanup::Kept, Some(why))
                }));
            }
            finishing.finish(closed);
            host.waker.wake(WorkerEvent::CleanupRow);
        });
        job
    }

    pub(super) fn begin_replies_impl(&mut self, jobs: Vec<ReplyJob>) -> ReplyBatch {
        let batch = ReplyBatch::new(jobs.len());
        for jobs in per_machine(jobs, |job| job.env().cloned()) {
            let landing = batch.clone();
            let mut host = self.for_worker();
            std::thread::spawn(move || {
                for job in jobs {
                    // A panicking send still lands, with nothing sent, or quit would wait on it.
                    let sent = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
                        run_reply_job(&job, &mut host)
                    }));
                    landing.land(sent.unwrap_or_default());
                    host.waker.wake(WorkerEvent::Reply);
                }
            });
        }
        batch
    }

    pub(super) fn begin_focus_impl(&mut self, request: FocusRequest) -> FocusJob {
        let job = FocusJob::default();
        let finishing = job.clone();
        let mut host = self.clone();
        std::thread::spawn(move || {
            // A panic still settles, or no other agent could be gone to.
            let result = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
                focus_agent_with_host(&request, &mut host)
            }))
            .unwrap_or_else(|_| {
                Err(FocusError::Host(
                    "going to the agent failed unexpectedly".into(),
                ))
            });
            finishing.finish(result);
            host.waker.wake(WorkerEvent::Focus);
        });
        job
    }

    pub(super) fn begin_review_launch_impl(
        &mut self,
        request: ReviewLaunchRequest,
    ) -> ReviewLaunchJob {
        let job = ReviewLaunchJob::default();
        let finishing = job.clone();
        let mut host = self.clone();
        std::thread::spawn(move || {
            // A panicking launch still settles, or quit would wait on it forever.
            let result = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
                let project_archived = super::super::review::request_project_archived(&request);
                launch_reviewer_with_host(
                    &request.task,
                    &request.profiles,
                    request.project.as_deref(),
                    project_archived,
                    request.host_kind,
                    &mut host,
                )
            }))
            .unwrap_or_else(|_| {
                Err(ReviewLaunchError::Host(
                    "reviewer launch failed unexpectedly".into(),
                ))
            });
            finishing.finish(result);
            host.waker.wake(WorkerEvent::ReviewLaunch);
        });
        job
    }
}
