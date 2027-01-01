//! Host call counts behind a reply delivery, a batch dispatch, a bulk cleanup and `--merge`,
//! measured through logging stand-ins for `git`, `herdr`, `rex` and `gh` against real git
//! repositories in a temp dir.
//!
//! Each test runs again in a child process whose `PATH` leads with the stand-ins, so the test
//! process's own `PATH` never changes. The measurements are ignored and print their counts:
//! `cargo test --lib dispatch::perf_tests -- --ignored --test-threads=1 --nocapture`.

use std::fs;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::{Duration, Instant, SystemTime};

use uuid::Uuid;

use super::host::herdr_worktree_directory;
use super::tests::{profiles, rex_reports, rex_stub};
use super::*;
use crate::agents::{AgentProfiles, MergeMethod};
use crate::domain::{AgentHost, Dispatch, DomainState, ProvenanceOrigin, TaskScope};

static SEQ: AtomicU64 = AtomicU64::new(0);

/// Where the child process runs the measurement: the bench root.
const BENCH_ROOT: &str = "TSK_PERF_BENCH_ROOT";

/// A temp root whose `bin/` leads the measuring child's `PATH`, with a `git` that logs each
/// call to `calls.log` and runs the real one.
struct Bench {
    root: PathBuf,
    log: PathBuf,
}

impl Bench {
    /// In the test process: run the test `name` again in a child process whose `PATH` leads
    /// with a new bench's `bin/`, print what it printed, then remove the bench; `None`. In that
    /// child: the bench.
    fn child(name: &str) -> Option<Self> {
        if let Some(root) = std::env::var_os(BENCH_ROOT) {
            let root = PathBuf::from(root);
            let log = root.join("calls.log");
            return Some(Self { root, log });
        }
        let root = std::env::temp_dir().join(format!(
            "tsk-perf-{name}-{}-{}",
            std::process::id(),
            SEQ.fetch_add(1, Ordering::Relaxed)
        ));
        let bin = root.join("bin");
        fs::create_dir_all(&bin).expect("bin");
        let bench = Self {
            log: root.join("calls.log"),
            root,
        };
        let real = Command::new("sh")
            .args(["-c", "command -v git"])
            .output()
            .expect("which git");
        let real = String::from_utf8_lossy(&real.stdout).trim().to_string();
        assert!(!real.is_empty(), "git on PATH");
        bench.script(
            "git",
            &format!(
                "printf 'git %s\\n' \"$*\" >> '{}'\nexec '{real}' \"$@\"\n",
                bench.log.display()
            ),
        );
        let mut path = bin.into_os_string();
        if let Some(old) = std::env::var_os("PATH") {
            path.push(":");
            path.push(old);
        }
        let output = Command::new(std::env::current_exe().expect("test binary"))
            .args([
                &format!("dispatch::perf_tests::{name}"),
                "--exact",
                "--include-ignored",
                "--nocapture",
                "--test-threads=1",
            ])
            .env("PATH", path)
            .env(BENCH_ROOT, &bench.root)
            .output()
            .expect("measure");
        let _ = fs::remove_dir_all(&bench.root);
        println!("{}", String::from_utf8_lossy(&output.stdout));
        println!("{}", String::from_utf8_lossy(&output.stderr));
        assert!(
            output.status.success(),
            "{name} failed in its child process"
        );
        None
    }

    /// Write an executable `bin/<name>` with `body` after the shebang.
    fn script(&self, name: &str, body: &str) -> PathBuf {
        let file = self.root.join("bin").join(name);
        crate::test_stub::write_stub(&file, format!("#!/bin/sh\n{body}"), 0o755);
        file
    }

    fn reset(&self) {
        fs::write(&self.log, "").expect("log");
        let _ = fs::write(self.root.join("rex.log"), "");
    }

    fn calls(&self) -> Vec<String> {
        let mut calls: Vec<String> = fs::read_to_string(&self.log)
            .unwrap_or_default()
            .lines()
            .map(str::to_string)
            .collect();
        calls.extend(
            fs::read_to_string(self.root.join("rex.log"))
                .unwrap_or_default()
                .lines()
                .map(|line| format!("rex {line}")),
        );
        calls
    }

    /// Calls per program, and every call, for the report.
    fn report(&self, what: &str, started: Instant) -> std::collections::BTreeMap<String, usize> {
        let calls = self.calls();
        let mut counts = std::collections::BTreeMap::new();
        for call in &calls {
            let program = call.split(' ').next().unwrap_or_default().to_string();
            *counts.entry(program).or_insert(0) += 1;
        }
        println!(
            "MEASURE {what}: total={} {:?} elapsed={:.2}s",
            calls.len(),
            counts,
            started.elapsed().as_secs_f64()
        );
        for call in &calls {
            println!("    {call}");
        }
        counts
    }

    fn git(&self, dir: &Path, args: &[&str]) {
        let output = Command::new("git")
            .arg("-C")
            .arg(dir)
            .args(["-c", "user.email=t@t", "-c", "user.name=t"])
            .args(args)
            .output()
            .expect("git");
        assert!(output.status.success(), "{args:?}: {output:?}");
    }

    /// A repository `name` with one commit on `main`, pushed to a bare `origin` whose HEAD it
    /// knows, so default base resolution fetches as it does for a real clone.
    fn repo(&self, name: &str) -> PathBuf {
        let origin = self.root.join(format!("{name}-origin.git"));
        let project = self.root.join(name);
        fs::create_dir_all(&origin).expect("origin");
        fs::create_dir_all(&project).expect("project");
        self.git(&origin, &["init", "-q", "--bare", "-b", "main"]);
        self.git(&project, &["init", "-q", "-b", "main"]);
        self.git(&project, &["commit", "-q", "--allow-empty", "-m", "init"]);
        self.git(
            &project,
            &["remote", "add", "origin", &origin.to_string_lossy()],
        );
        self.git(&project, &["push", "-q", "-u", "origin", "main"]);
        self.git(&project, &["fetch", "-q", "origin"]);
        self.git(&project, &["remote", "set-head", "origin", "main"]);
        project
    }
}

/// `k` tasks per project, assigned to the `implementer` profile, numbered.
fn tasks(projects: &[&Path], k: usize) -> (DomainState, Vec<Uuid>) {
    let mut state = DomainState::new();
    let mut ids = Vec::new();
    for project in projects {
        for index in 0..k {
            ids.push(
                state
                    .create_assigned(
                        format!("Perf task {index}"),
                        None,
                        TaskScope::Project {
                            path: project.to_string_lossy().into_owned(),
                        },
                        ProvenanceOrigin::Manual,
                        None,
                        Some("implementer".into()),
                    )
                    .expect("task"),
            );
        }
    }
    state.assign_numbers_for_persistence();
    (state, ids)
}

fn rex_host(bench: &Bench, label: &str) -> SystemDispatchHost {
    let stub = rex_stub(&bench.root, label);
    SystemDispatchHost::in_state_dir(bench.root.join("state"))
        .on(HostKind::Rex)
        .with_rex(&stub)
        .in_rex(rex::RexHere {
            block: None,
            session: Some("session:stub".into()),
        })
}

/// Launch every task in `ids` through the system host's batch path and record each launch.
fn batch_dispatch(
    state: &mut DomainState,
    ids: &[Uuid],
    profiles: &AgentProfiles,
    host: &mut SystemDispatchHost,
) {
    let jobs = ids
        .iter()
        .map(|id| check_task(state, *id, profiles, HostKind::Rex).expect("eligible"))
        .collect::<Vec<_>>();
    let batch = host.begin_launches(jobs);
    let mut landed = Vec::new();
    let deadline = Instant::now() + Duration::from_secs(120);
    while landed.len() < ids.len() {
        assert!(Instant::now() < deadline, "batch never landed");
        landed.extend(batch.take_landed());
        std::thread::sleep(Duration::from_millis(10));
    }
    for (job, outcome) in landed {
        let launched = outcome.expect("launched");
        commit_launch(state, job, launched).expect("commit");
    }
}

/// Run a board bulk cleanup of every task in `ids` through the system host and wait for it.
fn bulk_cleanup(state: &DomainState, ids: &[Uuid], host: &mut SystemDispatchHost) {
    let plan = ids
        .iter()
        .map(|id| cleanup_plan(state, *id, CleanupRefs::Fetch).expect("plan"))
        .collect::<Vec<_>>();
    let job = CleanupJob::new(plan.len());
    host.begin_cleanup(job.clone(), plan, HostKind::Rex);
    let deadline = Instant::now() + Duration::from_secs(120);
    loop {
        assert!(Instant::now() < deadline, "cleanup never settled");
        if let Some((rows, true)) = job.snapshot() {
            for row in rows {
                match row {
                    CleanupSlot::Done(Ok(result)) => {
                        assert_eq!(result.worktree, WorktreeCleanup::Removed)
                    }
                    other => panic!("row did not clean: {other:?}"),
                }
            }
            return;
        }
        std::thread::sleep(Duration::from_millis(10));
    }
}

/// How many logged calls contain `needle`.
fn count(calls: &[String], needle: &str) -> usize {
    calls.iter().filter(|call| call.contains(needle)).count()
}

/// A batch dispatch, then a bulk cleanup, of three tasks in one repository: each asks the
/// repository's setup once (is it a repository, which base, does the base exist), and still
/// does every task's own git work.
#[test]
fn a_batch_in_one_repository_asks_its_setup_once() {
    let Some(bench) = Bench::child("a_batch_in_one_repository_asks_its_setup_once") else {
        return;
    };
    let (path, profiles) = profiles();
    let project = bench.repo("repo");
    let (mut state, ids) = tasks(&[&project], 3);
    let mut host = rex_host(&bench, "t1-implementer");
    bench.reset();
    batch_dispatch(&mut state, &ids, &profiles, &mut host);
    let calls = bench.calls();
    assert_eq!(count(&calls, "worktree add"), 3, "{calls:#?}");
    assert_eq!(count(&calls, "rev-parse --show-toplevel"), 1, "{calls:#?}");
    assert_eq!(
        count(&calls, "config --local --null --get-regexp ^remote"),
        1,
        "{calls:#?}"
    );
    assert_eq!(
        count(&calls, "for-each-ref --format=%(refname)%09"),
        1,
        "{calls:#?}"
    );

    // The stub has one tab for all three, which is no other task's.
    let own = [("block:b", "agent", "window:w")];
    super::tests::rex_layout(&bench.root, &["window:w"], &own);
    bench.reset();
    bulk_cleanup(&state, &ids, &mut host);
    let calls = bench.calls();
    assert_eq!(count(&calls, "status --porcelain"), 3, "{calls:#?}");
    assert_eq!(count(&calls, "show-ref --quiet --verify"), 1, "{calls:#?}");
    fs::remove_dir_all(path).expect("cleanup");
}

/// When the remote probe fails in a batch, the conservative `false` (commit-only) fallback is
/// cached for the whole batch: Git is asked once, and every task gets the same commit-only prompt.
#[test]
fn a_failing_remote_probe_in_a_batch_caches_commit_only_for_the_whole_batch() {
    let Some(bench) =
        Bench::child("a_failing_remote_probe_in_a_batch_caches_commit_only_for_the_whole_batch")
    else {
        return;
    };
    // Wrap the logging git shim so ONLY the remote-config probe fails with exit 128.
    let git_shim = bench.root.join("bin").join("git");
    let existing = fs::read_to_string(&git_shim).expect("git shim");
    let failing = existing.replacen(
        "exec ",
        "case \"$*\" in *\"config --local --null --get-regexp\"*) echo 'simulated git failure' >&2; exit 128 ;; esac\nexec ",
        1,
    );
    assert_ne!(failing, existing);
    crate::test_stub::write_stub(&git_shim, failing, 0o755);

    let (path, profiles) = profiles();
    let project = bench.repo("repo");
    let (mut state, ids) = tasks(&[&project], 2);
    for id in &ids {
        state.set_base(*id, Some("main".into())).expect("base");
    }
    let mut host = rex_host(&bench, "t1-implementer");
    bench.reset();
    batch_dispatch(&mut state, &ids, &profiles, &mut host);
    let calls = bench.calls();
    assert_eq!(
        count(&calls, "config --local --null --get-regexp ^remote"),
        1,
        "failed probe must be cached for the whole batch: {calls:#?}"
    );
    for id in &ids {
        let prompt = state
            .get(*id)
            .and_then(|task| task.dispatch.as_ref())
            .and_then(|record| record.argv.last())
            .expect("prompt");
        assert!(
            prompt.contains("Do not push it or open a pull request"),
            "{prompt}"
        );
        assert!(
            !prompt.contains("Push and open a pull request into"),
            "{prompt}"
        );
    }
    fs::remove_dir_all(path).expect("cleanup");
}

/// A batch spanning two repositories—one with a local-path bare remote and one with no
/// remote—probes each repository once and gives opposite pull-request instructions.
#[test]
fn a_two_repo_batch_distinguishes_local_path_remote_from_no_remote() {
    let Some(bench) =
        Bench::child("a_two_repo_batch_distinguishes_local_path_remote_from_no_remote")
    else {
        return;
    };
    let (path, profiles) = profiles();
    let with_remote = bench.repo("with-remote");
    let no_remote = bench.root.join("no-remote");
    fs::create_dir_all(&no_remote).expect("no-remote");
    bench.git(&no_remote, &["init", "-q", "-b", "main"]);
    bench.git(&no_remote, &["commit", "-q", "--allow-empty", "-m", "init"]);

    let (mut state, ids) = tasks(&[&with_remote, &no_remote], 2);
    for id in &ids {
        state.set_base(*id, Some("main".into())).expect("base");
    }
    let mut host = rex_host(&bench, "t1-implementer");
    bench.reset();
    batch_dispatch(&mut state, &ids, &profiles, &mut host);
    let calls = bench.calls();
    assert_eq!(
        count(&calls, "config --local --null --get-regexp ^remote"),
        2,
        "one probe per repository: {calls:#?}"
    );
    for id in &ids[..2] {
        let prompt = state
            .get(*id)
            .and_then(|task| task.dispatch.as_ref())
            .and_then(|record| record.argv.last())
            .expect("prompt");
        assert!(
            prompt.contains("Push and open a pull request into main"),
            "local-path remote repo should ask for a PR: {prompt}"
        );
    }
    for id in &ids[2..] {
        let prompt = state
            .get(*id)
            .and_then(|task| task.dispatch.as_ref())
            .and_then(|record| record.argv.last())
            .expect("prompt");
        assert!(
            prompt.contains("Do not push it or open a pull request"),
            "no-remote repo should ask for commits only: {prompt}"
        );
    }
    fs::remove_dir_all(path).expect("cleanup");
}

#[test]
#[ignore = "measures host calls; run on demand"]
fn measure_herdr_reply_delivery() {
    let Some(bench) = Bench::child("measure_herdr_reply_delivery") else {
        return;
    };
    for labelled in [true, false] {
        let (state, ids) = tasks(&[Path::new("/repos/app")], 1);
        let id = ids[0];
        let number = state.get(id).and_then(|task| task.number).expect("n");
        let name = agent_name(number, "implementer");
        let label = if labelled { name.as_str() } else { "" };
        bench.script(
            "herdr",
            &format!(
                "printf 'herdr %s\\n' \"$*\" >> '{log}'\n\
                 case \"$1 $2\" in\n\
                 'pane list') printf '{{\"result\":{{\"panes\":[{{\"pane_id\":\"w1:p1\",\"label\":\"{label}\"}}]}}}}' ;;\n\
                 'agent get') printf '{{\"result\":{{\"agent\":{{\"name\":\"{name}\"}}}}}}' ;;\n\
                 'pane get') printf '{{\"result\":{{\"pane\":{{\"label\":\"{label}\",\"cwd\":\"/tmp\"}}}}}}' ;;\n\
                 *) printf '{{}}' ;;\n\
                 esac\n",
                log = bench.log.display()
            ),
        );
        let mut task = state.get(id).expect("task").clone();
        task.dispatch = Some(Dispatch {
            argv: vec!["runner".into()],
            worktree: "/tmp/worktree".into(),
            branch: format!("tsk/t{number}-perf"),
            base: None,
            base_ref: None,
            base_commit: None,
            base_remote: None,
            host: AgentHost::Herdr,
            session: "w1".into(),
            at: SystemTime::now(),
            cleaned: false,
            env: None,
            operation_id: None,
        });
        let mut host = SystemDispatchHost::in_state_dir(bench.root.join("state"));
        bench.reset();
        let started = Instant::now();
        let (route, check) = start_route_checked(
            &DomainState::default(),
            &task,
            "you",
            HostKind::Herdr,
            &mut host,
        );
        assert_eq!(route, StartRoute::Plain);
        let delivery = deliver_reply(&task, &check, "unblocked", Some("yes"), &mut host);
        assert_eq!(delivery, Some(Delivery::Sent));
        let what = if labelled {
            "herdr unblock (labelled pane)"
        } else {
            "herdr unblock (unlabelled pane)"
        };
        bench.report(what, started);
    }
}

#[test]
#[ignore = "measures host calls; run on demand"]
fn measure_rex_reply_delivery() {
    let Some(bench) = Bench::child("measure_rex_reply_delivery") else {
        return;
    };
    let (path, profiles) = profiles();
    let project = bench.repo("repo");
    let (mut state, ids) = tasks(&[&project], 1);
    let number = state.get(ids[0]).and_then(|task| task.number).expect("n");
    let mut host = rex_host(&bench, &agent_name(number, "implementer"));
    batch_dispatch(&mut state, &ids, &profiles, &mut host);
    rex_reports(&bench.root, &["working"], "2.1.318", None);
    let task = state.get(ids[0]).expect("task").clone();
    bench.reset();
    let started = Instant::now();
    let (route, check) = start_route_checked(
        &DomainState::default(),
        &task,
        "you",
        HostKind::Rex,
        &mut host,
    );
    assert_eq!(route, StartRoute::Plain);
    let delivery = deliver_reply(&task, &check, "unblocked", Some("yes"), &mut host);
    assert_eq!(delivery, Some(Delivery::Sent));
    bench.report("rex unblock", started);
    fs::remove_dir_all(path).expect("cleanup");
}

#[test]
#[ignore = "measures host calls; run on demand"]
fn measure_rex_batch_dispatch_and_bulk_cleanup() {
    let Some(bench) = Bench::child("measure_rex_batch_dispatch_and_bulk_cleanup") else {
        return;
    };
    for repos in [1usize, 2] {
        let (path, profiles) = profiles();
        let projects = (0..repos)
            .map(|index| bench.repo(&format!("of{repos}-repo{index}")))
            .collect::<Vec<_>>();
        let refs = projects.iter().map(PathBuf::as_path).collect::<Vec<_>>();
        let per_repo = if repos == 1 { 10 } else { 5 };
        let (mut state, ids) = tasks(&refs, per_repo);
        let mut host = rex_host(&bench, "t1-implementer");
        bench.reset();
        let started = Instant::now();
        batch_dispatch(&mut state, &ids, &profiles, &mut host);
        bench.report(
            &format!("rex batch dispatch K={} in {repos} repo(s)", ids.len()),
            started,
        );

        let cleaned = &ids[..8.min(ids.len())];
        let cleaned = if repos == 1 {
            cleaned.to_vec()
        } else {
            // Four per repository.
            ids.iter()
                .enumerate()
                .filter(|(index, _)| index % per_repo < 4)
                .map(|(_, id)| *id)
                .collect()
        };
        bench.reset();
        let started = Instant::now();
        bulk_cleanup(&state, &cleaned, &mut host);
        bench.report(
            &format!("rex bulk cleanup K={} in {repos} repo(s)", cleaned.len()),
            started,
        );
        fs::remove_dir_all(path).expect("cleanup");
    }
}

#[test]
#[ignore = "measures host calls; run on demand"]
fn measure_merge_then_clean_with_delete_branch_on_merge_off() {
    let Some(bench) = Bench::child("measure_merge_then_clean_with_delete_branch_on_merge_off")
    else {
        return;
    };
    let project = bench.repo("repo");
    let (mut state, ids) = tasks(&[&project], 1);
    let id = ids[0];
    let number = state.get(id).and_then(|task| task.number).expect("n");
    let host = rex_host(&bench, &agent_name(number, "implementer"));
    // A dispatch from long ago, built by hand: no fetch of this repository ran in this process,
    // so the cleanup's fetch is not answered by a fresh fetch window.
    let branch = format!("tsk/t{number}-perf");
    let worktree = bench
        .root
        .join("state/worktrees/repo")
        .join(herdr_worktree_directory(&branch));
    bench.git(
        &project,
        &[
            "worktree",
            "add",
            "-q",
            "-b",
            &branch,
            &worktree.to_string_lossy(),
            "origin/main",
        ],
    );
    let record = Dispatch {
        argv: vec!["runner".into()],
        worktree: worktree.to_string_lossy().into_owned(),
        branch: branch.clone(),
        base: Some("origin/main".into()),
        base_ref: Some("refs/remotes/origin/main".into()),
        base_commit: None,
        base_remote: Some("origin".into()),
        host: AgentHost::Rex,
        session: "session:stub/window:w".into(),
        at: SystemTime::now(),
        cleaned: false,
        env: None,
        operation_id: None,
    };
    state.record_dispatch(id, record.clone()).expect("record");
    // The agent's work: one commit, pushed, so only GitHub's word says it merged (a squash).
    bench.git(&worktree, &["commit", "-q", "--allow-empty", "-m", "work"]);
    bench.git(&worktree, &["push", "-q", "origin", &record.branch]);
    let tip = Command::new("git")
        .arg("-C")
        .arg(&worktree)
        .args(["rev-parse", "HEAD"])
        .output()
        .expect("tip");
    let tip = String::from_utf8_lossy(&tip.stdout).trim().to_string();
    let merged = bench.root.join("merged");
    let gh = bench.script(
        "gh",
        &format!(
            "printf 'gh %s\\n' \"$*\" >> '{log}'\n\
             case \"$1 $2\" in\n\
             'pr view') if [ -e '{merged}' ]; then state=MERGED; else state=OPEN; fi; \
             printf '{{\"number\":42,\"url\":\"u\",\"state\":\"%s\",\"headRefOid\":\"{tip}\",\"baseRefName\":\"main\"}}' \"$state\" ;;\n\
             'pr merge') touch '{merged}' ;;\n\
             'repo view') printf '{{\"deleteBranchOnMerge\":false}}' ;;\n\
             *) exit 1 ;;\n\
             esac\n",
            log = bench.log.display(),
            merged = merged.display()
        ),
    );
    let mut host = host.with_gh(&gh);
    let _ = &record;
    bench.reset();
    let started = Instant::now();
    // What `tsk clean T12 --merge` runs: the cached inspection, the merge, then the cleanup.
    let preview =
        inspect_cleanup_cached_with_host(&state, id, HostKind::Rex, &mut host).expect("preview");
    assert!(!preview.inspection.dirty);
    let row = MergeRow {
        task_id: id,
        number,
        project: preview.project,
        record: preview.record,
    };
    let outcome = pr::merge_row(&mut host, &row, MergeMethod::Squash).expect("merged");
    assert_eq!(outcome.remote_branch_left, Some(true));
    let result = clean_with_host(&mut state, id, HostKind::Rex, &mut host).expect("cleaned");
    assert_eq!(result.branch, BranchCleanup::Removed);
    bench.report("--merge then clean (deleteBranchOnMerge=false)", started);
}
