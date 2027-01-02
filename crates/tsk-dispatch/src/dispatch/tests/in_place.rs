//! Dispatches that work on a branch in the project's own folder.

use std::fs;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::time::SystemTime;

use uuid::Uuid;

use crate::agents::{AgentProfiles, DispatchSettings};
use crate::domain::{
    AgentHost, BlockOn, CheckoutMode, CleanupOutcome, Dispatch, DomainState, EnvId, HumanStatus,
    ProvenanceOrigin, ReviewDraft, TaskScope,
};
use crate::store::TaskStore;

use super::super::check::LaunchOn;
use super::super::*;
use super::kit::*;
use super::rex::{rex_log, rex_repo, rex_stub};

struct Folder {
    root: PathBuf,
    project: PathBuf,
    profiles: AgentProfiles,
    state: DomainState,
    host: SystemDispatchHost,
    agent_host: AgentHost,
}

impl Folder {
    fn new(name: &str) -> Self {
        let (root, project) = rex_repo(name);
        fs::create_dir_all(root.join("state")).expect("state dir");
        let stub = rex_stub(&root, "t1-implementer");
        let host = SystemDispatchHost::in_state_dir(root.join("state"))
            .on(HostKind::Rex)
            .with_rex(&stub)
            .in_rex_session(Some("session:stub".into()));
        let mut folder = Self {
            root,
            project,
            profiles: AgentProfiles::default(),
            state: DomainState::new(),
            host,
            agent_host: AgentHost::Rex,
        };
        folder.checkouts(Some("branch"), None, None);
        folder
    }

    fn task(&mut self, title: &str) -> Uuid {
        let scope = TaskScope::Project {
            path: self.project.to_string_lossy().into_owned(),
        };
        let assignee = Some("implementer".into());
        let origin = ProvenanceOrigin::Manual;
        let id = self
            .state
            .create_assigned(title, None, scope, origin, None, assignee)
            .expect("task");
        self.state.assign_numbers_for_persistence();
        self.save();
        id
    }

    /// Set `checkout` in `[dispatch]`, in the project's settings and in the agent's profile,
    /// `None` for not set.
    fn checkouts(&mut self, dispatch: Option<&str>, project: Option<&str>, own: Option<&str>) {
        let line = |value: Option<&str>| {
            value.map_or(String::new(), |value| format!("checkout = \"{value}\"\n"))
        };
        let config = format!(
            "[dispatch]\n{}[project.'{}']\n{}[agent.implementer]\ncommand = [\"runner\"]\n{}",
            line(dispatch),
            self.project.display(),
            line(project),
            line(own)
        );
        fs::write(self.root.join("state/config.toml"), config).expect("config");
        self.profiles = AgentProfiles::load(self.root.join("state")).expect("profiles");
    }

    fn clean(&mut self, id: Uuid) {
        clean_with_host(&mut self.state, id, HostKind::Rex, &mut self.host).expect("clean");
        self.save();
        self.close_tab();
    }

    fn previews_in_folder(&mut self, id: Uuid) -> bool {
        let base = Some("main");
        preview_prompt(&self.state, id, &self.profiles, base, &mut self.host)
            .expect("preview")
            .checkout
            == CheckoutMode::Branch
    }

    /// `record` works in the project folder, or in the one worktree beside it.
    fn assert_place(&self, record: &Dispatch, in_folder: bool, case: &str) {
        let worktree = Path::new(&record.worktree);
        assert_eq!(worktree == self.project, in_folder, "{case}");
        assert_eq!(self.worktrees(), if in_folder { 1 } else { 2 }, "{case}");
    }

    fn save(&mut self) {
        let store = TaskStore::new(self.root.join("state"));
        store.save(&self.state).expect("save");
    }

    fn dispatch(&mut self, id: Uuid, again: bool) -> Result<DispatchResult, String> {
        let launched = run_with_host_base(
            &mut self.state,
            id,
            &self.profiles,
            again,
            HostKind::Rex,
            Some("main"),
            &mut self.host,
        );
        self.save();
        launched.map_err(|error| error.to_string())
    }

    fn git(&self, args: &[&str]) -> String {
        let output = Command::new("git")
            .arg("-C")
            .arg(&self.project)
            .args(["-c", "user.name=t", "-c", "user.email=t@example.com"])
            .args(args)
            .output()
            .expect("git");
        assert!(output.status.success(), "{args:?}: {output:?}");
        String::from_utf8_lossy(&output.stdout).trim().to_string()
    }

    /// The stub's tab is gone, and its agent with it.
    fn close_tab(&self) {
        close_tab(&self.root);
    }

    /// Another process launches `task` right now, or stopped at `stage`.
    fn launching(&self, task: Uuid, stage: LaunchStage, branch: &str) -> LaunchClaim {
        let (claim, _) = LaunchClaim::take(&self.root.join("state"), task).expect("claim");
        let note = LaunchNote {
            stage,
            project: self.project.clone(),
            replaces: None,
            record: Dispatch {
                argv: Vec::new(),
                worktree: self.project.to_string_lossy().into_owned(),
                branch: branch.into(),
                base: None,
                base_ref: None,
                base_commit: None,
                base_remote: None,
                host: self.agent_host,
                session: String::new(),
                at: SystemTime::now(),
                cleaned: false,
                env: None,
                operation_id: None,
            },
            agent: "t1-implementer".into(),
            launcher: String::new(),
            naming: None,
            tabs_before: None,
            undo: None,
        };
        claim.note(&note).expect("note");
        claim
    }

    fn head(&self) -> String {
        self.git(&["rev-parse", "--abbrev-ref", "HEAD"])
    }

    fn worktrees(&self) -> usize {
        self.git(&["worktree", "list"]).lines().count()
    }
}

fn close_tab(root: &Path) {
    let closed = r#"{"session_id":"session:stub","windows":[]}"#;
    fs::write(root.join("windows.json"), closed).expect("windows");
    fs::write(root.join("blocks.json"), r#"{"blocks":[]}"#).expect("blocks");
}

impl Drop for Folder {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.root);
    }
}

#[test]
fn a_dispatch_works_on_a_branch_in_the_project_folder_and_cleanup_only_closes_its_tab() {
    let mut folder = Folder::new("in-place");
    let id = folder.task("Fix login");
    let preview = preview_prompt(
        &folder.state,
        id,
        &folder.profiles,
        Some("main"),
        &mut folder.host,
    )
    .expect("preview");
    assert_eq!(preview.checkout, CheckoutMode::Branch);

    let result = folder.dispatch(id, false).expect("dispatch");
    assert_eq!(Path::new(&result.record.worktree), folder.project);
    assert_eq!(preview.worktree.as_ref(), Some(&result.record.worktree));
    assert_eq!(folder.head(), "tsk/t1-fix-login");
    assert_eq!(folder.worktrees(), 1, "no worktree");
    let cwd = format!("\"cwd\":\"{}\"", folder.project.display());
    assert!(rex_log(&folder.root).contains(&cwd));

    fs::write(folder.project.join("unsaved.txt"), "work").expect("write");
    let cleaned = clean_with_host(&mut folder.state, id, HostKind::Rex, &mut folder.host)
        .expect("uncommitted work is no reason to refuse: nothing is removed");
    assert_eq!(cleaned.worktree, WorktreeCleanup::ProjectFolder);
    assert_eq!(cleaned.workspace, WorkspaceCleanup::Removed);
    assert_eq!(cleaned.outcome(), CleanupOutcome::ProjectFolder);
    assert_eq!(folder.head(), "tsk/t1-fix-login");
    assert!(folder.project.join("unsaved.txt").exists());
}

#[test]
fn the_first_checkout_that_is_set_decides_where_the_agent_works() {
    for (dispatch, project, own, in_folder) in [
        (None, None, None, false),
        (Some("branch"), None, None, true),
        (Some("branch"), Some("worktree"), None, false),
        (Some("worktree"), Some("branch"), None, true),
        (Some("worktree"), Some("worktree"), Some("branch"), true),
        (Some("branch"), Some("branch"), Some("worktree"), false),
    ] {
        let case = format!("{dispatch:?}, {project:?}, {own:?}");
        let mut folder = Folder::new("order");
        folder.checkouts(dispatch, project, own);
        let id = folder.task("Fix login");
        assert_eq!(folder.previews_in_folder(id), in_folder, "{case}");
        let result = folder.dispatch(id, false).expect("dispatch");
        folder.assert_place(&result.record, in_folder, &case);
    }
}

/// The task's own word wins over each setting, before its first launch and after a cleanup.
#[test]
fn a_tasks_own_checkout_wins_over_every_setting() {
    for (settings, own, in_folder) in [
        ("branch", CheckoutMode::Worktree, false),
        ("worktree", CheckoutMode::Branch, true),
    ] {
        let mut folder = Folder::new("own-checkout");
        folder.checkouts(Some(settings), Some(settings), Some(settings));
        let id = folder.task("Fix login");
        let set = |folder: &mut Folder, to| {
            folder
                .state
                .set_checkout_batch(&[id], to)
                .expect("checkout");
            folder.save();
        };
        set(&mut folder, Some(own));
        assert_eq!(folder.previews_in_folder(id), in_folder, "{own:?}");
        let record = folder.dispatch(id, false).expect("dispatch").record;
        folder.assert_place(&record, in_folder, own.name());
        // Said while its agent runs, it counts once that is cleaned up.
        set(&mut folder, None);
        assert_eq!(folder.previews_in_folder(id), in_folder, "{own:?} runs");
        folder.close_tab();
        let record = folder.dispatch(id, true).expect("again").record;
        folder.assert_place(&record, in_folder, "the same place");
        folder.clean(id);
        folder.git(&["switch", "-q", "main"]);
        assert_eq!(folder.previews_in_folder(id), !in_folder, "{own:?} cleaned");
        let record = folder.dispatch(id, true).expect("again").record;
        folder.assert_place(&record, !in_folder, "the settings decide now");
    }
}

#[test]
fn a_relaunch_keeps_the_place_of_the_dispatch_whatever_the_profile_says_by_then() {
    for (first, then) in [("branch", "worktree"), ("worktree", "branch")] {
        let mut folder = Folder::new("profile-relaunch");
        folder.checkouts(None, None, Some(first));
        let id = folder.task("Fix login");
        let before = folder.dispatch(id, false).expect("dispatch").record;
        folder.close_tab();
        folder.checkouts(None, None, Some(then));
        let in_folder = first == "branch";
        assert_eq!(folder.previews_in_folder(id), in_folder, "{first}");
        let after = folder.dispatch(id, true).expect("again").record;
        assert_eq!(after.worktree, before.worktree, "{first}");
        folder.assert_place(&after, in_folder, first);
    }
}

#[test]
fn a_relaunch_after_a_cleanup_follows_the_profile_as_it_is_by_then() {
    for (first, then) in [("branch", "worktree"), ("worktree", "branch")] {
        let mut folder = Folder::new("profile-cleaned");
        folder.checkouts(None, None, Some(first));
        let id = folder.task("Fix login");
        folder.dispatch(id, false).expect("dispatch");
        folder.clean(id);
        // The task's branch stays checked out here, and git takes it in one place only.
        folder.git(&["switch", "-q", "main"]);
        folder.checkouts(None, None, Some(then));
        let in_folder = then == "branch";
        assert_eq!(folder.previews_in_folder(id), in_folder, "{then}");
        let record = folder.dispatch(id, true).expect("again").record;
        folder.assert_place(&record, in_folder, then);
    }
}

/// Each kind of work that Git knows of, and nothing of it is touched.
#[test]
fn uncommitted_changes_refuse_a_launch_and_stay() {
    for (case, file) in [
        ("untracked", "mine.txt"),
        ("modified", "tracked.txt"),
        ("staged", "tracked.txt"),
    ] {
        let mut folder = Folder::new("in-place-dirty");
        fs::write(folder.project.join("tracked.txt"), "was").expect("write");
        folder.git(&["add", "-A"]);
        folder.git(&["commit", "-q", "-m", "tracked"]);
        let id = folder.task("Fix login");
        fs::write(folder.project.join(file), "mine").expect("write");
        if case == "staged" {
            folder.git(&["add", "-A"]);
        }
        let before = folder.git(&["status", "--porcelain"]);
        let refused = folder.dispatch(id, false).expect_err(case);
        assert!(refused.contains("uncommitted changes"), "{case}: {refused}");
        assert_eq!(folder.head(), "main", "{case}");
        assert_eq!(folder.git(&["branch", "--list", "tsk/*"]), "", "{case}");
        assert_eq!(folder.git(&["status", "--porcelain"]), before, "{case}");
        assert_eq!(folder.git(&["stash", "list"]), "", "{case}");
        // A refused launch leaves no note that would hold the folder.
        let other = folder.task("Another");
        let refused = folder.dispatch(other, false).expect_err(case);
        assert!(refused.contains("uncommitted changes"), "{case}: {refused}");
    }
}

#[test]
fn one_task_works_in_the_folder_until_it_is_done() {
    let mut folder = Folder::new("in-place-one");
    let first = folder.task("First");
    let second = folder.task("Second");
    folder.dispatch(first, false).expect("first");
    let refused = folder.dispatch(second, false).expect_err("held");
    assert!(refused.contains("T1 works in"), "{refused}");
    // Its agent or a person switched away: the task still works there.
    folder.git(&["switch", "-q", "main"]);
    let refused = folder.dispatch(second, false).expect_err("held");
    assert!(refused.contains("T1 works in"), "{refused}");
    assert_eq!(folder.head(), "main");

    let done = HumanStatus::Done;
    folder.state.set_status(first, done).expect("done");
    folder.save();
    let refused = folder.dispatch(second, false).expect_err("agent runs");
    assert!(refused.contains("the agent of T1 still runs"), "{refused}");
    folder.close_tab();
    folder.dispatch(second, false).expect("free");
    assert_eq!(folder.head(), "tsk/t2-second");
}

/// Cleanup leaves the branch before checked out, with work that nobody merged: the next branch
/// starts from its own base all the same.
#[test]
fn the_next_task_starts_from_its_base_and_not_from_the_branch_before() {
    let mut folder = Folder::new("in-place-next");
    let ids = [folder.task("First"), folder.task("Second")];
    let base = folder.git(&["rev-parse", "main"]);
    folder.dispatch(ids[0], false).expect("first");
    fs::write(folder.project.join("first.txt"), "first").expect("write");
    folder.git(&["add", "first.txt"]);
    folder.git(&["commit", "-q", "-m", "first"]);
    folder.clean(ids[0]);
    assert_eq!(folder.head(), "tsk/t1-first");
    let record = folder.dispatch(ids[1], false).expect("second").record;
    assert_eq!(folder.head(), "tsk/t2-second");
    assert_eq!(folder.git(&["rev-parse", "HEAD"]), base);
    assert_eq!(record.base.as_deref(), Some("main"));
    assert_eq!(record.base_commit, Some(base));
    assert!(!folder.project.join("first.txt").exists());
    assert_eq!(
        folder.git(&["log", "-1", "--format=%s", "tsk/t1-first"]),
        "first"
    );
}

/// Two launches at once, or one whose record is not saved yet: each has its note before it
/// switches anything.
#[test]
fn a_launch_under_way_holds_the_folder_and_a_dead_one_only_with_an_agent_or_its_branch() {
    let mut folder = Folder::new("in-place-launching");
    let first = folder.task("First");
    let second = folder.task("Second");
    let held = |folder: &mut Folder, why: &str| {
        let refused = folder.dispatch(second, false).expect_err("held");
        assert!(refused.contains(why), "{refused}");
        assert_eq!(folder.git(&["branch", "--list", "tsk/t2*"]), "");
    };
    let running = folder.launching(first, LaunchStage::Creating, "tsk/t1-first");
    held(&mut folder, "T1 was just launched in");
    drop(running);
    folder.git(&["switch", "-q", "-c", "tsk/t1-first"]);
    held(&mut folder, "a launch of T1 was interrupted in");
    folder.git(&["switch", "-q", "main"]);
    drop(folder.launching(first, LaunchStage::Launching, "tsk/t1-first"));
    held(&mut folder, "a launch of T1 was interrupted in");
    drop(folder.launching(first, LaunchStage::Created, "tsk/t1-first"));
    folder
        .dispatch(second, false)
        .expect("nothing of it is there");
}

#[test]
fn a_task_on_its_own_branch_still_refuses_beside_another() {
    let mut folder = Folder::new("in-place-beside");
    let first = folder.task("First");
    let second = folder.task("Second");
    folder.dispatch(first, false).expect("first");
    folder.clean(first);
    folder.dispatch(second, false).expect("second");
    folder.git(&["switch", "-q", "tsk/t1-first"]);
    let refused = folder.dispatch(first, true).expect_err("T2 is there");
    assert!(refused.contains("T2 works in"), "{refused}");
}

/// A task takes its settings as they were when it was checked, also when its launch comes later.
#[test]
fn a_setting_changed_between_check_and_launch_does_not_move_the_agent() {
    for (at_check, by_then) in [("branch", "worktree"), ("worktree", "branch")] {
        let mut folder = Folder::new("in-place-snapshot");
        folder.checkouts(Some(at_check), None, None);
        let id = folder.task("Fix login");
        folder
            .state
            .set_base(id, Some("main".into()))
            .expect("base");
        folder.save();
        let settings = DispatchSettings::load(folder.root.join("state")).expect("settings");
        let job = check_task(&folder.state, id, &folder.profiles, HostKind::Rex)
            .expect("eligible")
            .with_dispatch_settings(Ok(settings));
        folder.checkouts(Some(by_then), Some(by_then), Some(by_then));
        let launched = launch_bulk_job(&job, &mut folder.host).expect("launch");
        folder.assert_place(&launched.record, at_check == "branch", at_check);
    }
}

/// Two processes at once: whichever is first, never do both switch.
#[test]
fn two_launches_at_once_leave_one_agent_in_the_folder() {
    let mut folder = Folder::new("in-place-at-once");
    let ids = [folder.task("First"), folder.task("Second")];
    for id in ids {
        folder
            .state
            .set_base(id, Some("main".into()))
            .expect("base");
    }
    folder.save();
    let gate = std::sync::Barrier::new(2);
    let launched: Vec<_> = std::thread::scope(|scope| {
        let launches = ids.map(|id| {
            let job = check_task(&folder.state, id, &folder.profiles, HostKind::Rex);
            let (job, mut host) = (job.expect("eligible"), folder.host.clone());
            let gate = &gate;
            scope.spawn(move || {
                gate.wait();
                launch_bulk_job(&job, &mut host)
            })
        });
        launches.map(|launch| launch.join().expect("thread")).into()
    });
    let running: Vec<_> = launched.iter().flatten().collect();
    assert!(running.len() <= 1, "{launched:?}");
    for refused in launched.iter().filter_map(|launch| launch.as_ref().err()) {
        let said = refused.to_string();
        assert!(said.contains("was just launched in"), "{said}");
    }
    match running.first() {
        Some(launch) => assert_eq!(folder.head(), launch.record.branch),
        None => assert_eq!(folder.head(), "main"),
    }
}

/// A marked set launches one by one: the first has the folder, and each other one says who has it.
#[test]
fn a_marked_set_gets_one_agent_into_the_folder() {
    let mut folder = Folder::new("in-place-marked");
    let ids = [folder.task("First"), folder.task("Second")];
    for id in ids {
        folder
            .state
            .set_base(id, Some("main".into()))
            .expect("base");
    }
    folder.save();
    let jobs = ids.map(|id| {
        check_task(&folder.state, id, &folder.profiles, HostKind::Rex).expect("eligible")
    });
    let batch = folder.host.begin_launches(jobs.into());
    let asked = std::time::Instant::now();
    while !batch.all_landed() {
        assert!(asked.elapsed().as_secs() < 30, "never landed");
        std::thread::sleep(std::time::Duration::from_millis(5));
    }
    let landed = batch.take_landed();
    assert_eq!(landed[0].0.id, ids[0]);
    assert!(landed[0].1.is_ok(), "{:?}", landed[0].1);
    let refused = landed[1].1.as_ref().expect_err("held").to_string();
    assert!(refused.contains("T1 was just launched in"), "{refused}");
    assert_eq!(folder.head(), "tsk/t1-first");
}

/// A done starts the next task at once, while the agent before it may still be there.
#[test]
fn a_released_task_waits_for_the_agent_before_it_to_leave_the_folder() {
    for closes in [false, true] {
        let mut folder = Folder::new("in-place-released");
        let ids = [folder.task("First"), folder.task("Second")];
        folder
            .state
            .set_base(ids[1], Some("main".into()))
            .expect("base");
        folder.state.set_after(ids[1], &[1]).expect("after");
        folder
            .state
            .set_status(ids[1], HumanStatus::Ready)
            .expect("ready");
        folder.save();
        folder.dispatch(ids[0], false).expect("first");
        let root = folder.root.clone();
        let closing = std::thread::spawn(move || {
            std::thread::sleep(std::time::Duration::from_millis(300));
            if closes {
                close_tab(&root);
            }
        });
        let store = TaskStore::new(folder.root.join("state"));
        folder.state.complete(ids[0]).expect("done");
        let released = save_releasing_with_host(
            &store,
            &mut folder.state,
            "you",
            HostKind::Rex,
            None,
            &mut folder.host,
        )
        .expect("done");
        closing.join().expect("thread");
        let task = store.load().expect("load").get(ids[1]).expect("T2").clone();
        match (closes, &released[0].start) {
            (true, ReleasedStart::Dispatched(_)) => {
                assert_eq!(folder.head(), "tsk/t2-second");
                assert_eq!(task.status, HumanStatus::Started);
            }
            (false, ReleasedStart::BackToReady(why)) => {
                assert!(why.contains("the agent of T1 still runs"), "{why}");
                assert_eq!(folder.head(), "tsk/t1-first");
                assert_eq!((task.status, task.dispatch), (HumanStatus::Ready, None));
            }
            (_, start) => panic!("{start:?}"),
        }
    }
}

/// What an interrupted launch left in the folder is no worktree to take away when its task goes to
/// another machine: the folder stays, with everything in it.
#[test]
fn a_launch_cut_off_in_the_folder_removes_nothing_of_it_for_another_machine() {
    let mut folder = Folder::new("in-place-moves");
    let id = folder.task("First");
    folder.git(&["switch", "-q", "-c", "tsk/t1-first"]);
    drop(folder.launching(id, LaunchStage::Created, "tsk/t1-first"));
    fs::write(folder.project.join("mine.txt"), "mine").expect("write");
    folder.close_tab();
    let job = check_task(&folder.state, id, &folder.profiles, HostKind::Rex);
    let mut job = job.expect("eligible");
    job.on = LaunchOn::There {
        env: EnvId::parse("box-22222222").expect("id"),
        here: HostKind::Rex,
        checkouts_here: vec![folder.project.clone()],
    };
    // This board has no way to the other machine, which is as far as a launch there gets.
    let launched = launch_with_host(&job, None, &mut folder.host);
    assert!(
        matches!(launched, Err(DispatchError::OtherEnvironment(_))),
        "{launched:?}"
    );
    assert!(folder.project.join("mine.txt").exists());
    assert_eq!(folder.head(), "tsk/t1-first");
}

/// Git takes a branch in one place only, and a dispatch in the folder leaves its branch there.
#[test]
fn a_cleaned_task_gets_no_worktree_while_its_branch_is_in_the_folder() {
    let mut folder = Folder::new("in-place-then-worktree");
    let id = folder.task("Fix login");
    folder.dispatch(id, false).expect("dispatch");
    folder.clean(id);
    folder.checkouts(Some("worktree"), None, None);
    let refused = folder.dispatch(id, true).expect_err("in two places");
    let folder_name = folder.project.display().to_string();
    assert_eq!(
        refused,
        format!(
            "tsk/t1-fix-login is still checked out in {folder_name}; switch that folder to another \
             branch, then dispatch again"
        )
    );
    assert_eq!(folder.worktrees(), 1);
    folder.git(&["switch", "-q", "main"]);
    let record = folder.dispatch(id, true).expect("again").record;
    folder.assert_place(&record, false, "a worktree now");
}

/// Merged or not, the branch is the user's to switch away from.
#[test]
fn cleanup_keeps_a_merged_branch_and_one_that_is_not() {
    for merged in [false, true] {
        let mut folder = Folder::new("in-place-merged");
        let id = folder.task("Fix login");
        folder.dispatch(id, false).expect("dispatch");
        folder.git(&["commit", "-q", "--allow-empty", "-m", "work"]);
        let tip = folder.git(&["rev-parse", "HEAD"]);
        if merged {
            folder.git(&["branch", "-f", "main", "HEAD"]);
        }
        let plan = cleanup_plan(&folder.state, id, CleanupRefs::Cached).expect("plan");
        let preview = inspect_planned(&plan, HostKind::Rex, &mut folder.host).expect("inspect");
        assert!(preview.in_folder());
        assert_eq!(preview.inspection.branch_merged, merged);
        let cleaned = clean_with_host(&mut folder.state, id, HostKind::Rex, &mut folder.host);
        let cleaned = cleaned.expect("clean");
        assert_eq!(cleaned.branch, BranchCleanup::Kept);
        assert_eq!(cleaned.branch_reason, Some(BranchRetentionReason::InFolder));
        assert_eq!(folder.head(), "tsk/t1-fix-login");
        assert_eq!(folder.git(&["rev-parse", "HEAD"]), tip);
        let task = folder.state.get(id).expect("task");
        assert!(task.dispatch.as_ref().is_some_and(|record| record.cleaned));
    }
}

/// The same in Herdr: a plain workspace on the folder, and no call that makes or removes a worktree.
#[test]
fn herdr_gets_a_plain_workspace_on_the_folder_and_cleanup_closes_only_a_known_one() {
    for label in ["t1-implementer", "notes"] {
        let mut folder = Folder::new("in-place-herdr");
        let herdr = folder.root.join("herdr");
        let script = format!(
            "#!/bin/sh\necho \"$*\" >> \"{0}/herdr.log\"\ncase \"$1 $2\" in\n\
             'workspace create') echo '{{\"result\":{{\"workspace\":{{\"workspace_id\":\"w7\"}},\
             \"root_pane\":{{\"pane_id\":\"w7:p1\"}}}}}}' ;;\n\
             'pane list') echo '{{\"result\":{{\"panes\":[{{\"pane_id\":\"w7:p1\",\
             \"label\":\"{label}\"}}]}}}}' ;;\n\
             *) echo '{{\"result\":{{}}}}' ;;\nesac\n",
            folder.root.display()
        );
        crate::test_stub::write_stub(&herdr, script, 0o755);
        folder.host = SystemDispatchHost::in_state_dir(folder.root.join("state")).with_herdr(herdr);
        let id = folder.task("Fix login");
        let launched = run_with_host_base(
            &mut folder.state,
            id,
            &folder.profiles,
            false,
            HostKind::Herdr,
            Some("main"),
            &mut folder.host,
        )
        .expect("dispatch");
        assert_eq!(launched.record.session, "w7");
        folder.assert_place(&launched.record, true, label);
        folder.save();
        let cleaned = clean_with_host(&mut folder.state, id, HostKind::Herdr, &mut folder.host);
        let cleaned = cleaned.expect("clean");
        let log = fs::read_to_string(folder.root.join("herdr.log")).expect("log");
        let created = format!(
            "workspace create --cwd {} --label T1 Fix login --no-focus",
            folder.project.display()
        );
        assert!(log.lines().any(|line| line == created), "{log}");
        assert!(!log.contains("worktree "), "{log}");
        let known = label == "t1-implementer";
        assert_eq!(log.contains("workspace close w7"), known, "{log}");
        assert_eq!(cleaned.workspace_warning.is_none(), known);
        let said = match known {
            true => WorkspaceCleanup::Removed,
            false => WorkspaceCleanup::Kept,
        };
        assert_eq!(cleaned.workspace, said, "{label}");
    }
}

/// A plain workspace is new each time, so one that was opened for an interrupted launch is used
/// again when that launch is refused and comes back.
#[test]
fn an_interrupted_launch_that_is_refused_opens_one_herdr_workspace() {
    let mut folder = Folder::new("in-place-herdr-again");
    let herdr = folder.root.join("herdr");
    let script = format!(
        "#!/bin/sh\necho \"$*\" >> \"{0}/herdr.log\"\ncase \"$1 $2\" in\n\
         'workspace create') echo '{{\"result\":{{\"workspace\":{{\"workspace_id\":\"w7\"}},\
         \"root_pane\":{{\"pane_id\":\"w7:p1\"}}}}}}' ;;\n\
         'pane list') echo '{{\"result\":{{\"panes\":[{{\"pane_id\":\"w7:p1\"}}]}}}}' ;;\n\
         *) echo '{{\"result\":{{}}}}' ;;\nesac\n",
        folder.root.display()
    );
    crate::test_stub::write_stub(&herdr, script, 0o755);
    folder.host = SystemDispatchHost::in_state_dir(folder.root.join("state")).with_herdr(herdr);
    folder.agent_host = AgentHost::Herdr;
    let id = folder.task("First");
    folder.git(&["branch", "tsk/t1-first"]);
    drop(folder.launching(id, LaunchStage::Created, "tsk/t1-first"));
    fs::write(folder.project.join("mine.txt"), "mine").expect("write");
    for _ in 0..2 {
        let refused = run_with_host_base(
            &mut folder.state,
            id,
            &folder.profiles,
            false,
            HostKind::Herdr,
            Some("main"),
            &mut folder.host,
        )
        .expect_err("uncommitted");
        assert!(
            refused.to_string().contains("uncommitted changes"),
            "{refused}"
        );
    }
    let log = fs::read_to_string(folder.root.join("herdr.log")).expect("log");
    assert_eq!(log.matches("workspace create").count(), 1, "{log}");
}

/// A switch changes the whole checkout, whichever folder of it a project is.
#[test]
fn two_projects_in_one_repository_share_its_checkout() {
    let mut folder = Folder::new("in-place-nested");
    let root = folder.project.clone();
    fs::create_dir_all(root.join("api")).expect("api");
    fs::write(root.join("api/a.txt"), "a").expect("file");
    folder.git(&["add", "-A"]);
    folder.git(&["commit", "-q", "-m", "api"]);
    let first = folder.task("First");
    folder.project = root.join("api");
    let second = folder.task("Second");
    folder.dispatch(first, false).expect("first");
    let refused = folder.dispatch(second, false).expect_err("one checkout");
    assert!(refused.contains("T1 works in"), "{refused}");
    // An interrupted launch below the root is found again.
    let branch = folder.head();
    let api = root.join("api");
    let find = |host: &mut SystemDispatchHost, name: &str| {
        let by = WorktreeBy {
            path: &api,
            branch: Some(name),
        };
        let found = host.find_worktree(&api, by).expect("git");
        found.map(|found| found.path)
    };
    assert_eq!(find(&mut folder.host, &branch), Some(api.clone()));
    assert_eq!(find(&mut folder.host, "main"), None);
}

#[test]
fn a_switch_never_costs_work_that_git_does_not_mention() {
    // An ignored file that the base has.
    let mut folder = Folder::new("in-place-ignored");
    let id = folder.task("Fix login");
    fs::write(folder.project.join(".env"), "theirs").expect("env");
    folder.git(&["add", "-f", ".env"]);
    folder.git(&["commit", "-q", "-m", "env"]);
    folder.git(&["switch", "-q", "-c", "mine", "HEAD~1"]);
    fs::write(folder.project.join(".git/info/exclude"), ".env\n").expect("ignore");
    fs::write(folder.project.join(".env"), "secret").expect("env");
    folder.dispatch(id, false).expect_err("would replace it");
    let env = fs::read_to_string(folder.project.join(".env")).expect("env");
    assert_eq!((env.as_str(), folder.head().as_str()), ("secret", "mine"));

    // Commits that are on no branch.
    let mut folder = Folder::new("in-place-detached");
    let id = folder.task("Fix login");
    folder.git(&["switch", "-q", "--detach"]);
    folder.git(&["commit", "-q", "--allow-empty", "-m", "loose"]);
    let refused = folder.dispatch(id, false).expect_err("loose commit");
    assert!(refused.contains("on no branch"), "{refused}");
}

/// Git gives the status of the hook, though it has switched.
#[test]
fn a_failing_checkout_hook_does_not_hide_the_switch() {
    let mut folder = Folder::new("in-place-hook");
    let id = folder.task("Fix login");
    let hook = folder.project.join(".git/hooks/post-checkout");
    fs::create_dir_all(hook.parent().expect("hooks")).expect("hooks");
    crate::test_stub::write_stub(&hook, "#!/bin/sh\nexit 1\n", 0o755);
    folder.dispatch(id, false).expect("it has switched");
    assert_eq!(folder.head(), "tsk/t1-fix-login");
}

#[test]
fn a_tag_named_like_the_branch_does_not_detach_the_folder() {
    let mut folder = Folder::new("in-place-tag");
    let id = folder.task("Fix login");
    folder.git(&["tag", "main"]);
    let result = folder.dispatch(id, false).expect("dispatch");
    let error = DispatchError::Store("disk full".into());
    unrecorded(&mut folder.host, &launch_of(&result), error);
    assert_eq!(folder.git(&["symbolic-ref", "HEAD"]), "refs/heads/main");
}

#[test]
fn uncommitted_work_is_the_tasks_while_its_branch_is_there_and_a_reviewer_needs_that_branch() {
    let mut folder = Folder::new("in-place-look");
    let id = folder.task("Fix login");
    let record = folder.dispatch(id, false).expect("dispatch").record;
    let project = folder.project.clone();
    fs::write(folder.project.join("more.txt"), "more").expect("write");
    let look = |folder: &mut Folder| {
        let project = folder.project.clone();
        folder
            .host
            .inspect_cleanup_cached(&project, &record, HostKind::Rex)
            .expect("inspect")
    };
    let inspection = look(&mut folder);
    assert!(inspection.dirty && inspection.target_matches);
    assert_eq!(inspection.dirty_files, ["more.txt"]);
    assert_eq!(folder.host.confirm_branch(&project, &record), Ok(()));

    folder.git(&["switch", "-q", "main"]);
    assert!(!look(&mut folder).dirty, "not this task's any more");
    let refused = folder
        .host
        .confirm_branch(&project, &record)
        .expect_err("main");
    assert!(refused.contains("another branch"), "{refused}");
}

/// A reviewer reads what is checked out: with another branch there it would review that one.
#[test]
fn a_reviewer_launches_only_while_the_tasks_branch_is_in_the_folder() {
    let mut folder = Folder::new("in-place-review");
    folder.profiles = profiles_from(
        "[agent.implementer]\ncommand = [\"runner\"]\n[agent.pi]\ncommand = [\"pi\"]\n",
    );
    let id = folder.task("Fix login");
    folder.dispatch(id, false).expect("dispatch");
    let review = ReviewDraft {
        on: BlockOn::Agent("pi".into()),
        ..ReviewDraft::default()
    };
    folder
        .state
        .review_batch(&[id], &review, "you")
        .expect("review");
    let task = folder.state.get(id).expect("task").clone();
    let launch = |folder: &mut Folder| {
        let project = folder.project.clone();
        let (profiles, host) = (&folder.profiles, &mut folder.host);
        launch_reviewer_with_host(&task, profiles, Some(&project), false, HostKind::Rex, host)
    };
    folder.git(&["switch", "-q", "main"]);
    let refused = format!("{:?}", launch(&mut folder).expect_err("another branch"));
    assert!(
        refused.contains("has another branch checked out"),
        "{refused}"
    );
    folder.git(&["switch", "-q", "tsk/t1-fix-login"]);
    let launched = launch(&mut folder);
    assert!(launched.is_ok(), "{launched:?}");
}

#[test]
fn a_launch_that_was_not_recorded_goes_back_to_the_branch_before() {
    let mut folder = Folder::new("in-place-undo");
    let id = folder.task("Fix login");
    let result = folder.dispatch(id, false).expect("dispatch");
    let failed = || DispatchError::Store("disk full".into());
    fs::write(folder.project.join("work.txt"), "work").expect("write");
    let kept = unrecorded(&mut folder.host, &launch_of(&result), failed()).to_string();
    assert!(
        kept.contains("left behind: tsk/t1-fix-login checked out"),
        "{kept}"
    );
    assert!(folder.project.join("work.txt").exists());

    fs::remove_file(folder.project.join("work.txt")).expect("remove");
    let undone = unrecorded(&mut folder.host, &launch_of(&result), failed()).to_string();
    assert!(undone.contains("launch undone"), "{undone}");
    assert_eq!(folder.head(), "main");
    assert_eq!(folder.git(&["branch", "--list", "tsk/*"]), "");
    assert_eq!(folder.worktrees(), 1);
}

#[test]
fn a_relaunch_goes_back_to_the_tasks_branch() {
    let mut folder = Folder::new("in-place-again");
    let id = folder.task("Fix login");
    folder.dispatch(id, false).expect("dispatch");
    folder.git(&["commit", "-q", "--allow-empty", "-m", "work"]);
    let tip = folder.git(&["rev-parse", "HEAD"]);
    clean_with_host(&mut folder.state, id, HostKind::Rex, &mut folder.host).expect("clean");
    folder.save();
    folder.git(&["switch", "-q", "main"]);
    // The stub goes on listing the tab: a launch that fails goes back to where it was.
    let refused = folder.dispatch(id, true).expect_err("still open");
    assert!(refused.contains("still open"), "{refused}");
    assert_eq!(folder.head(), "main");
    assert_eq!(folder.git(&["rev-parse", "tsk/t1-fix-login"]), tip);

    folder.close_tab();
    folder.dispatch(id, true).expect("again");
    assert_eq!(folder.head(), "tsk/t1-fix-login");
    assert_eq!(folder.git(&["rev-parse", "HEAD"]), tip);
}
