use super::*;
use crate::dispatch::HostKind;
use crate::dispatch::{AgentNaming, EligibleDispatch, GitChecks, LaunchBatch};
use crate::domain::Dispatch;
#[cfg(unix)]
use std::os::unix::fs::PermissionsExt;

/// Mark `ids` on the board after saving them.
pub(super) fn marked(
    domain: &mut DomainState,
    model: &mut BoardModel,
    temp: &Temp,
    ids: &[uuid::Uuid],
) {
    temp.store.reload_merge_save(domain).expect("save");
    model.sync_from_domain(domain);
    apply_intent(domain, model, BoardIntent::ToggleMarkMode, None).expect("mark mode");
    for id in ids {
        select(domain, model, *id);
        apply_intent(domain, model, BoardIntent::MarkToggle, None).expect("mark");
    }
}

fn assign(domain: &mut DomainState, id: uuid::Uuid) {
    domain
        .assign(id, Some("builder".into()))
        .expect("assign builder");
}

fn number(domain: &DomainState, id: uuid::Uuid) -> String {
    format!(
        "T{}",
        domain.get(id).and_then(|task| task.number).expect("number")
    )
}

pub(super) fn earlier_dispatch() -> Dispatch {
    Dispatch {
        argv: vec!["true".into()],
        worktree: "/tmp/tsk-bulk-dispatch-earlier".into(),
        branch: "tsk/earlier".into(),
        base: Some("main".into()),
        base_ref: None,
        base_commit: None,
        base_remote: None,
        host: crate::domain::AgentHost::Herdr,
        session: "w0".into(),
        at: std::time::SystemTime::now(),
        cleaned: false,
        env: None,
        operation_id: None,
    }
}

/// Two assigned tasks, marked, on a saved board.
fn two_marked(label: &str) -> (Temp, DomainState, BoardModel, Vec<uuid::Uuid>) {
    let temp = Temp::new(label, &["builder"]);
    let (mut domain, mut model, ids) = board(&temp, &["first job", "second job"]);
    assign(&mut domain, ids[0]);
    assign(&mut domain, ids[1]);
    marked(&mut domain, &mut model, &temp, &ids);
    (temp, domain, model, ids)
}

fn step(
    temp: &Temp,
    domain: &mut DomainState,
    model: &mut BoardModel,
    intent: BoardIntent,
    recovery: &mut SaveRecovery<DomainState>,
    host: &mut impl DispatchHost,
    names: &mut Vec<AgentNaming>,
) -> bool {
    handle_board_intent_with_host(
        &temp.store,
        domain,
        model,
        intent,
        recovery,
        false,
        HostKind::Herdr,
        host,
        &mut |naming| names.push(naming),
    )
    .expect("board intent")
}

fn land(
    temp: &Temp,
    domain: &mut DomainState,
    model: &mut BoardModel,
    recovery: &mut SaveRecovery<DomainState>,
    names: &mut Vec<AgentNaming>,
) {
    super::land_bulk_dispatch_with_host(&temp.store, domain, model, recovery, &mut |naming| {
        names.push(naming)
    })
    .expect("landing never fails the board loop");
}

fn saved(temp: &Temp, id: uuid::Uuid) -> crate::domain::Task {
    temp.store
        .load()
        .expect("load")
        .get(id)
        .expect("saved task")
        .clone()
}

/// A host that leaves launches and git checks pending until the test lands them, like
/// the system host's background threads. It counts git checks made on the board thread.
pub(super) struct DeferredHost {
    inner: FakeHost,
    pub(super) batch: Option<(LaunchBatch, Vec<EligibleDispatch>)>,
    checks: Option<(GitChecks, Vec<std::path::PathBuf>)>,
    git_calls: usize,
    /// The way to the joined machines, none unless the test sets one.
    pub(super) router: crate::dispatch::exec::ExecutionRouter,
}

pub(super) fn deferred(temp: &Temp) -> DeferredHost {
    DeferredHost {
        inner: fake_host(temp),
        batch: None,
        checks: None,
        git_calls: 0,
        router: Default::default(),
    }
}

impl DispatchHost for DeferredHost {
    fn router(&self) -> crate::dispatch::exec::ExecutionRouter {
        self.router.clone()
    }
    fn is_git_repo(&mut self, project: &Path) -> Result<bool, String> {
        self.git_calls += 1;
        self.inner.is_git_repo(project)
    }
    fn resolve_base(&mut self, project: &Path) -> Result<String, String> {
        self.inner.resolve_base(project)
    }
    fn create_worktree(
        &mut self,
        project: &Path,
        branch: &str,
        base: Option<&str>,
        label: &str,
    ) -> Result<CreatedWorktree, String> {
        self.inner.create_worktree(project, branch, base, label)
    }
    fn root_pane(&mut self, workspace: &str) -> Result<String, crate::dispatch::RootPaneError> {
        self.inner.root_pane(workspace)
    }
    fn run_in_pane(&mut self, pane: &str, command: &str) -> Result<(), String> {
        self.inner.run_in_pane(pane, command)
    }
    fn begin_launches(&mut self, jobs: Vec<EligibleDispatch>) -> LaunchBatch {
        let batch = LaunchBatch::new(jobs.len());
        self.batch = Some((batch.clone(), jobs));
        batch
    }
    fn begin_git_checks(&mut self, projects: Vec<std::path::PathBuf>) -> GitChecks {
        let checks = GitChecks::default();
        self.checks = Some((checks.clone(), projects));
        checks
    }
    fn launcher_path(&self, workspace_id: &str) -> Result<PathBuf, String> {
        crate::dispatch::test_launcher_path(workspace_id)
    }
    fn write_launcher(&mut self, workspace_id: &str, _: &str) -> Result<PathBuf, String> {
        self.launcher_path(workspace_id)
    }
}

impl DeferredHost {
    /// Launch the next pending job through the real launch path and land its outcome.
    fn land_next(&mut self) {
        let (batch, jobs) = self.batch.as_mut().expect("launches started");
        let job = jobs.remove(0);
        let outcome = crate::dispatch::launch_bulk_job(&job, &mut self.inner);
        batch.land(job, outcome);
    }

    #[cfg(unix)]
    fn batch(&self) -> &LaunchBatch {
        &self.batch.as_ref().expect("launches started").0
    }
}

/// Assigned, unassigned, already dispatched, and a desk task: `ctrl+s` opens one card
/// that launches only the first and only starts the unassigned and dispatched ones.
/// Nothing changes and the marks stay while it is up; `y` starts and launches.
#[test]
fn ctrl_s_on_a_mixed_marked_set_opens_one_card_listing_launches_and_starts() {
    let temp = Temp::new("bulk-card", &["builder"]);
    let (mut domain, mut model, ids) =
        board(&temp, &["ready to go", "nobody yet", "launched before"]);
    assign(&mut domain, ids[0]);
    assign(&mut domain, ids[2]);
    temp.store.reload_merge_save(&mut domain).expect("save");
    domain
        .record_dispatch(ids[2], earlier_dispatch())
        .expect("earlier dispatch");
    temp.store.reload_merge_save(&mut domain).expect("save");
    domain
        .set_status(ids[2], HumanStatus::Ready)
        .expect("back to ready");
    let desk = domain
        .create(
            "desk errand",
            None,
            TaskScope::Global,
            ProvenanceOrigin::Manual,
            None,
        )
        .expect("desk task");
    assign(&mut domain, desk);
    marked(&mut domain, &mut model, &temp, &ids);
    // The desk task is not painted in this project's lens, so it cannot be marked here;
    // the card's check skips it with the single-task refusal wherever it is marked.
    let (launch, skipped) =
        super::check_marked_dispatches(&domain, [desk], &temp.profiles(), HostKind::Herdr);
    assert!(launch.is_empty());
    assert_eq!(
        skipped,
        [(
            number(&domain, desk),
            "not a project in a git repo".to_string()
        )]
    );
    let mut host = fake_host(&temp);

    let ctrl_s = key(&model, KeyCode::Char('s'), KeyModifiers::CONTROL);
    handle(&temp, &mut domain, &mut model, ctrl_s, &mut host);

    assert_eq!(host.launched, 0, "nothing launches before y");
    assert_eq!(model.input_mode(), BoardInputMode::DispatchConfirm);
    assert_eq!(model.marked_count(), 3, "the card keeps the marks");
    let prompt = model.dispatch_prompt().expect("bulk card");
    assert_eq!(
        prompt
            .launch
            .iter()
            .map(|eligible| eligible.id)
            .collect::<Vec<_>>(),
        [ids[0]]
    );
    assert!(prompt.skipped.is_empty(), "{:?}", prompt.skipped);
    // Unassigned and already-dispatched tasks only start: relaunch stays cursor-only.
    assert_eq!(
        prompt.start_only,
        [
            (number(&domain, ids[1]), ids[1]),
            (number(&domain, ids[2]), ids[2]),
        ]
    );

    let first = number(&domain, ids[0]);
    let painted = frame_text(&model, Rect::new(0, 0, 80, 30));
    for text in [
        "Dispatch 1 task?".to_string(),
        format!("{first}  @builder  from default"),
        "start only".to_string(),
        "started, no launch".to_string(),
        format!("▸ y  dispatch {first} · start"),
        "esc cancel".to_string(),
    ] {
        assert!(painted.contains(&text), "missing {text:?}:\n{painted}");
    }
    assert!(!painted.contains("checking…"), "{painted}");
    let narrow = frame_text(&model, Rect::new(0, 0, 40, 30));
    for text in ["@builder", "from default", "start only", "y  dispatch"] {
        assert!(narrow.contains(text), "40 columns lost {text:?}:\n{narrow}");
    }

    // `y` starts the start-only rows in one save and launches the rest.
    handle(
        &temp,
        &mut domain,
        &mut model,
        BoardIntent::ConfirmDispatch,
        &mut host,
    );
    assert_eq!((host.launched, host.ran), (1, 1), "only the first launches");
    for id in &ids {
        assert_eq!(saved(&temp, *id).status, HumanStatus::Started);
    }
    assert!(saved(&temp, ids[0]).dispatch.is_some());
    assert!(saved(&temp, ids[1]).dispatch.is_none());
    assert_eq!(
        saved(&temp, ids[2]).dispatch,
        domain.get(ids[2]).and_then(|task| task.dispatch.clone())
    );
}

/// F-2/F-10/F-11: `y` rechecks the start-only rows against the refreshed board. A row
/// assigned meanwhile is refused (its launch was never shown); a row finished meanwhile
/// stays done.
#[test]
fn y_rechecks_start_only_rows_changed_since_the_card_opened() {
    let temp = Temp::new("bulk-recheck", &["builder"]);
    let (mut domain, mut model, ids) = board(
        &temp,
        &["launches", "assigned meanwhile", "finished meanwhile"],
    );
    assign(&mut domain, ids[0]);
    marked(&mut domain, &mut model, &temp, &ids);
    let mut host = fake_host(&temp);
    handle(
        &temp,
        &mut domain,
        &mut model,
        BoardIntent::PrimaryVerb,
        &mut host,
    );
    let prompt = model.dispatch_prompt().expect("card").clone();
    assert_eq!(prompt.start_only.len(), 2);

    let mut other = temp.store.load().expect("load");
    other
        .assign(ids[1], Some("builder".into()))
        .expect("assign elsewhere");
    other.complete(ids[2]).expect("done elsewhere");
    temp.store
        .reload_merge_save(&mut other)
        .expect("save elsewhere");

    handle(
        &temp,
        &mut domain,
        &mut model,
        BoardIntent::ConfirmDispatch,
        &mut host,
    );
    assert_eq!(host.ran, 1, "only the shown launch runs");
    assert_eq!(saved(&temp, ids[0]).status, HumanStatus::Started);
    assert_eq!(saved(&temp, ids[1]).status, HumanStatus::Open, "refused");
    assert!(saved(&temp, ids[1]).dispatch.is_none());
    assert_eq!(saved(&temp, ids[2]).status, HumanStatus::Done);
    let message = model.message().unwrap_or_default().to_string();
    assert!(
        message.contains(&number(&domain, ids[1]))
            && message.contains("assigned since the card opened"),
        "{message}"
    );
}

/// F-7: a set where nothing would launch (unassigned, already dispatched) is the plain
/// batch: no card, and a broken config.toml is never read.
#[test]
fn a_set_with_nothing_to_launch_never_reads_config() {
    let temp = Temp::new("bulk-no-launch", &["builder"]);
    let (mut domain, mut model, ids) = board(&temp, &["dispatched", "unassigned"]);
    assign(&mut domain, ids[0]);
    temp.store.reload_merge_save(&mut domain).expect("save");
    domain
        .record_dispatch(ids[0], earlier_dispatch())
        .expect("earlier dispatch");
    temp.store.reload_merge_save(&mut domain).expect("save");
    domain
        .set_status(ids[0], HumanStatus::Ready)
        .expect("ready");
    marked(&mut domain, &mut model, &temp, &ids);
    std::fs::write(temp.dir.join("config.toml"), "not toml [").expect("break config");
    let mut host = fake_host(&temp);
    handle(
        &temp,
        &mut domain,
        &mut model,
        BoardIntent::PrimaryVerb,
        &mut host,
    );
    assert_eq!(model.dispatch_prompt(), None);
    assert_eq!(host.ran, 0);
    for id in &ids {
        assert_eq!(saved(&temp, *id).status, HumanStatus::Started);
    }
}

/// The palette's absolute start on a set with a launch lists a done task as a status
/// correction and starts it on `y`, in the same undo batch, as its plain batch would.
#[test]
fn palette_start_on_a_launching_set_corrects_a_done_task() {
    let temp = Temp::new("bulk-done-correction", &["builder"]);
    let (mut domain, mut model, ids) = board(&temp, &["launches", "was done"]);
    assign(&mut domain, ids[0]);
    temp.store.reload_merge_save(&mut domain).expect("save");
    domain.complete(ids[1]).expect("done");
    temp.store.reload_merge_save(&mut domain).expect("save");
    model.sync_from_domain(&domain);
    apply_intent(&mut domain, &mut model, BoardIntent::ToggleDoneDrawer, None).expect("drawer");
    apply_intent(&mut domain, &mut model, BoardIntent::ToggleMarkMode, None).expect("mark mode");
    for id in &ids {
        select(&mut domain, &mut model, *id);
        apply_intent(&mut domain, &mut model, BoardIntent::MarkToggle, None).expect("mark");
    }
    assert_eq!(model.marked_count(), 2);
    let mut host = fake_host(&temp);
    handle(
        &temp,
        &mut domain,
        &mut model,
        BoardIntent::SetStatus(HumanStatus::Started),
        &mut host,
    );
    let prompt = model.dispatch_prompt().expect("card").clone();
    assert_eq!(prompt.launch.len(), 1);
    assert_eq!(prompt.start_only, [(number(&domain, ids[1]), ids[1])]);
    let painted = frame_text(&model, Rect::new(0, 0, 80, 30));
    assert!(
        painted.contains("status correction, no launch"),
        "{painted}"
    );
    let undo_before = domain.undo_len();
    handle(
        &temp,
        &mut domain,
        &mut model,
        BoardIntent::ConfirmDispatch,
        &mut host,
    );
    assert_eq!(host.ran, 1, "only the assigned task launches");
    assert_eq!(saved(&temp, ids[0]).status, HumanStatus::Started);
    assert_eq!(saved(&temp, ids[1]).status, HumanStatus::Started);
    assert!(saved(&temp, ids[1]).dispatch.is_none());
    assert_eq!(domain.undo_len(), undo_before + 1);
    handle(&temp, &mut domain, &mut model, BoardIntent::Undo, &mut host);
    assert_eq!(saved(&temp, ids[1]).status, HumanStatus::Done);
}

/// F-15: the card's start-only rows are one undo step; launches add none.
#[test]
fn the_start_only_rows_undo_as_one_batch() {
    let temp = Temp::new("bulk-undo", &["builder"]);
    let (mut domain, mut model, ids) = board(&temp, &["launches", "start only", "start only too"]);
    assign(&mut domain, ids[0]);
    domain
        .set_status(ids[2], HumanStatus::Ready)
        .expect("ready");
    marked(&mut domain, &mut model, &temp, &ids);
    let undo_before = domain.undo_len();
    let mut host = fake_host(&temp);
    handle(
        &temp,
        &mut domain,
        &mut model,
        BoardIntent::PrimaryVerb,
        &mut host,
    );
    handle(
        &temp,
        &mut domain,
        &mut model,
        BoardIntent::ConfirmDispatch,
        &mut host,
    );
    assert_eq!(host.ran, 1);
    assert_eq!(
        domain.undo_len(),
        undo_before + 1,
        "one entry for the whole card"
    );
    assert!(matches!(
        domain.last_undo(),
        Some(UndoEntry::Batch { entries }) if entries.len() == 2
    ));
    handle(&temp, &mut domain, &mut model, BoardIntent::Undo, &mut host);
    assert_eq!(
        saved(&temp, ids[0]).status,
        HumanStatus::Started,
        "launch stays"
    );
    assert_eq!(saved(&temp, ids[1]).status, HumanStatus::Open);
    assert_eq!(saved(&temp, ids[2]).status, HumanStatus::Ready);
}

/// The card opens at once without a git call on the board thread, and its rows say
/// `checking…` until the off-loop check lands.
#[test]
fn the_bulk_card_checks_git_off_the_event_loop() {
    let (temp, mut domain, mut model, ids) = two_marked("bulk-git");
    let mut host = deferred(&temp);
    let mut recovery = SaveRecovery::new();
    step(
        &temp,
        &mut domain,
        &mut model,
        BoardIntent::PrimaryVerb,
        &mut recovery,
        &mut host,
        &mut Vec::new(),
    );
    assert!(model
        .dispatch_prompt()
        .expect("card opens at once")
        .checking());
    assert_eq!(host.git_calls, 0, "no git call on the board thread");
    let painted = frame_text(&model, Rect::new(0, 0, 80, 30));
    assert!(painted.contains("from default  checking…"), "{painted}");

    let (checks, projects) = host.checks.take().expect("checks started");
    assert_eq!(
        projects,
        [std::path::PathBuf::from(PROJECT)],
        "one check per repo"
    );
    checks.finish(
        [(std::path::PathBuf::from(PROJECT), true)]
            .into_iter()
            .collect(),
    );
    assert!(model.poll_dispatch_checks());
    let prompt = model.dispatch_prompt().expect("card stays");
    assert!(!prompt.checking());
    assert_eq!(
        prompt
            .launch
            .iter()
            .map(|eligible| eligible.id)
            .collect::<Vec<_>>(),
        ids
    );
    let painted = frame_text(&model, Rect::new(0, 0, 80, 30));
    assert!(!painted.contains("checking…"), "{painted}");
}

/// When the git check leaves nothing to launch, the card closes with the refusal and
/// keeps the marks.
#[test]
fn a_bulk_card_whose_repos_are_not_git_closes_with_the_refusal() {
    let (temp, mut domain, mut model, _ids) = two_marked("bulk-git-none");
    let mut host = deferred(&temp);
    let mut recovery = SaveRecovery::new();
    step(
        &temp,
        &mut domain,
        &mut model,
        BoardIntent::PrimaryVerb,
        &mut recovery,
        &mut host,
        &mut Vec::new(),
    );
    let (checks, _) = host.checks.take().expect("checks started");
    checks.finish(
        [(std::path::PathBuf::from(PROJECT), false)]
            .into_iter()
            .collect(),
    );
    model.poll_dispatch_checks();
    assert!(model.dispatch_prompt().is_none());
    assert_eq!(model.input_mode(), BoardInputMode::Normal);
    assert_eq!(
        model.message(),
        Some("nothing to dispatch: not a project in a git repo")
    );
    assert_eq!(model.marked_count(), 2);
}

/// `y` launches each eligible task through the single-task path, saves each record with
/// `started`, names each agent only after its record is saved, and clears the marks;
/// `[x]` and the footer are clickable like the keys.
#[test]
fn y_on_the_bulk_card_launches_only_the_eligible_tasks() {
    let temp = Temp::new("bulk-y", &["builder"]);
    let (mut domain, mut model, ids) = board(&temp, &["first job", "second job", "idle"]);
    assign(&mut domain, ids[0]);
    assign(&mut domain, ids[1]);
    marked(&mut domain, &mut model, &temp, &ids);
    let mut host = fake_host(&temp);
    handle(
        &temp,
        &mut domain,
        &mut model,
        BoardIntent::PrimaryVerb,
        &mut host,
    );

    let hits = board_hit_map(Rect::new(0, 0, 80, 30), &model);
    let footer = |index: usize| {
        let hit = hits
            .regions
            .iter()
            .find(|hit| hit.target == QueueHitTarget::CleanupOption(index))
            .expect("the option line is clickable");
        map_board_mouse(&model, &hits, left_click(hit.area.x, hit.area.y))
    };
    // The one option line selects (a double click runs it); there is no second.
    assert_eq!(footer(0), Some(BoardIntent::CleanupClickOption(0)));
    assert!(!hits
        .regions
        .iter()
        .any(|hit| hit.target == QueueHitTarget::CleanupOption(1)));
    let close = hits
        .regions
        .iter()
        .find(|hit| hit.target == QueueHitTarget::ModalClose)
        .expect("[x]");
    assert_eq!(
        map_board_mouse(&model, &hits, left_click(close.area.x, close.area.y)),
        Some(BoardIntent::CancelDispatch)
    );

    let y = key(&model, KeyCode::Char('y'), KeyModifiers::NONE);
    assert_eq!(y, BoardIntent::ConfirmDispatch);
    let mut recovery = SaveRecovery::new();
    let mut names = Vec::new();
    step(
        &temp,
        &mut domain,
        &mut model,
        y,
        &mut recovery,
        &mut host,
        &mut names,
    );

    assert_eq!(host.launched, 2, "only the eligible tasks launch");
    for id in &ids[..2] {
        let saved = saved(&temp, *id);
        assert!(saved.dispatch.is_some(), "each launch is recorded");
        assert_eq!(saved.status, HumanStatus::Started);
    }
    assert!(saved(&temp, ids[2]).dispatch.is_none());
    let (first, second) = (number(&domain, ids[0]), number(&domain, ids[1]));
    assert_eq!(
        names
            .iter()
            .map(|naming| naming.name.as_str())
            .collect::<Vec<_>>(),
        [
            format!("{}-builder", first.to_lowercase()),
            format!("{}-builder", second.to_lowercase())
        ],
        "each saved launch names its agent"
    );
    assert_eq!(model.marked_count(), 0, "marks clear once the run starts");
    assert_eq!(model.input_mode(), BoardInputMode::Normal);
    assert!(!model.bulk_dispatch_running(), "the run is finished");
    assert_eq!(
        model.message(),
        Some(format!("dispatched {first} to @builder, {second} to @builder").as_str())
    );
}

/// A launch that fails is reported, names no agent, and does not stop the others.
#[test]
fn one_failed_launch_in_a_bulk_dispatch_does_not_stop_the_others() {
    let temp = Temp::new("bulk-fail", &["builder"]);
    let (mut domain, mut model, ids) = board(&temp, &["breaks here", "goes fine"]);
    assign(&mut domain, ids[0]);
    assign(&mut domain, ids[1]);
    marked(&mut domain, &mut model, &temp, &ids);
    let mut host = fake_host(&temp);
    host.fail_branch = Some("breaks".into());
    let mut recovery = SaveRecovery::new();
    let mut names = Vec::new();
    for intent in [BoardIntent::PrimaryVerb, BoardIntent::ConfirmDispatch] {
        step(
            &temp,
            &mut domain,
            &mut model,
            intent,
            &mut recovery,
            &mut host,
            &mut names,
        );
    }

    assert_eq!(host.launched, 2);
    assert!(saved(&temp, ids[0]).dispatch.is_none());
    assert!(saved(&temp, ids[1]).dispatch.is_some());
    let (failed, launched) = (number(&domain, ids[0]), number(&domain, ids[1]));
    assert_eq!(names.len(), 1, "no name for the failed launch");
    assert_eq!(
        names[0].name,
        format!("{}-builder", launched.to_lowercase())
    );
    let message = model.message().expect("outcome");
    assert!(
        message.contains(&format!("dispatched {launched} to @builder"))
            && message.contains(&format!("{failed} failed: herdr refused")),
        "{message}"
    );
}

/// Esc closes the card, launches nothing, and keeps the marked set.
#[test]
fn esc_on_the_bulk_dispatch_card_changes_nothing_and_keeps_marks() {
    let (temp, mut domain, mut model, _ids) = two_marked("bulk-esc");
    let before = temp.store.load().expect("load");
    let mut host = fake_host(&temp);
    handle(
        &temp,
        &mut domain,
        &mut model,
        BoardIntent::PrimaryVerb,
        &mut host,
    );
    let esc = super::board_keyboard_intent(
        &model,
        model.input_mode(),
        KeyEvent::new(KeyCode::Esc, KeyModifiers::NONE),
    );
    assert_eq!(esc, Some(BoardIntent::CancelDispatch));
    handle(
        &temp,
        &mut domain,
        &mut model,
        BoardIntent::CancelDispatch,
        &mut host,
    );

    assert_eq!(host.launched, 0);
    assert!(model.dispatch_prompt().is_none());
    assert_eq!(model.input_mode(), BoardInputMode::Normal);
    assert_eq!(model.marked_count(), 2, "Esc keeps the marked set");
    assert_eq!(temp.store.load().expect("load").tasks(), before.tasks());
}

/// A set where no start would launch starts as before: one batch, no card.
#[test]
fn a_marked_set_with_nothing_to_launch_starts_without_a_card() {
    let temp = Temp::new("bulk-none", &["builder"]);
    let (mut domain, mut model, ids) = board(&temp, &["nobody", "nobody either"]);
    marked(&mut domain, &mut model, &temp, &ids);
    let mut host = fake_host(&temp);
    handle(
        &temp,
        &mut domain,
        &mut model,
        BoardIntent::PrimaryVerb,
        &mut host,
    );

    assert_eq!((host.launched, host.ran), (0, 0));
    assert!(model.dispatch_prompt().is_none());
    assert_eq!(model.input_mode(), BoardInputMode::Normal);
    for id in &ids {
        assert_eq!(saved(&temp, *id).status, HumanStatus::Started);
    }
}

/// A set whose only launch is refused still starts the rest from the card; the refused
/// task stays unstarted.
#[test]
fn a_refused_launch_in_a_marked_set_stays_unstarted() {
    let temp = Temp::new("bulk-refused", &["builder"]);
    let (mut domain, mut model, ids) = board(&temp, &["unknown agent", "mine"]);
    domain
        .assign(ids[0], Some("builder".into()))
        .expect("assign");
    marked(&mut domain, &mut model, &temp, &ids);
    std::fs::write(
        temp.dir.join("config.toml"),
        "[agent.other]\ncommand = [\"true\"]\n",
    )
    .expect("drop the builder profile");
    let mut host = fake_host(&temp);
    handle(
        &temp,
        &mut domain,
        &mut model,
        BoardIntent::PrimaryVerb,
        &mut host,
    );
    let prompt = model.dispatch_prompt().expect("card").clone();
    assert!(prompt.launch.is_empty());
    assert_eq!(prompt.start_only, [(number(&domain, ids[1]), ids[1])]);
    assert_eq!(
        prompt.skipped,
        [(number(&domain, ids[0]), "unknown agent builder".to_string())]
    );
    let painted = frame_text(&model, Rect::new(0, 0, 80, 30));
    for text in ["Start 1 task?", "not started", "▸ y  start", "esc cancel"] {
        assert!(painted.contains(text), "missing {text:?}:\n{painted}");
    }
    handle(
        &temp,
        &mut domain,
        &mut model,
        BoardIntent::ConfirmDispatch,
        &mut host,
    );
    assert_eq!(saved(&temp, ids[0]).status, HumanStatus::Open);
    assert_eq!(saved(&temp, ids[1]).status, HumanStatus::Started);
    assert_eq!(host.ran, 0);
}

/// The palette's start targets the marked set too and opens the same card; it lists no
/// dispatch entries (dispatch again stays cursor-only).
#[test]
fn the_palette_start_opens_the_card_for_the_marked_set() {
    let (temp, mut domain, mut model, _ids) = two_marked("bulk-palette");
    let labels = model
        .available_commands()
        .into_iter()
        .map(|command| (command.label, command.intent))
        .collect::<Vec<_>>();
    assert!(labels.contains(&(
        "set status: started".to_string(),
        BoardIntent::SetStatus(HumanStatus::Started)
    )));
    assert!(!labels
        .iter()
        .any(|(label, _)| label.starts_with("dispatch")));
    let mut host = fake_host(&temp);
    apply_intent(
        &mut domain,
        &mut model,
        BoardIntent::OpenCommandPalette,
        None,
    )
    .expect("palette");
    let index = model
        .visible_commands()
        .iter()
        .position(|command| command.label == "set status: started")
        .expect("listed");
    handle(
        &temp,
        &mut domain,
        &mut model,
        BoardIntent::SelectCommand(index),
        &mut host,
    );
    assert_eq!(model.input_mode(), BoardInputMode::DispatchConfirm);
    assert_eq!(model.dispatch_prompt().expect("card").launch.len(), 2);
}

/// While launches land off the event loop the status row counts them, a second dispatch
/// and quit refuse (a quit would orphan launched agents), and each landing is saved on
/// its own.
#[test]
fn a_running_bulk_dispatch_reports_progress_and_holds_quit_until_it_lands() {
    let (temp, mut domain, mut model, ids) = two_marked("bulk-deferred");
    let mut host = deferred(&temp);
    let mut recovery = SaveRecovery::new();
    let mut names = Vec::new();
    for intent in [BoardIntent::PrimaryVerb, BoardIntent::ConfirmDispatch] {
        step(
            &temp,
            &mut domain,
            &mut model,
            intent,
            &mut recovery,
            &mut host,
            &mut names,
        );
    }
    assert_eq!(model.message(), Some("dispatching 1/2…"));
    assert!(model.bulk_dispatch_running());

    assert!(!step(
        &temp,
        &mut domain,
        &mut model,
        BoardIntent::Quit,
        &mut recovery,
        &mut host,
        &mut names,
    ));
    assert!(model
        .message()
        .is_some_and(|message| message.contains("quit when it finishes")));
    step(
        &temp,
        &mut domain,
        &mut model,
        BoardIntent::PrimaryVerb,
        &mut recovery,
        &mut host,
        &mut names,
    );
    assert!(model
        .message()
        .is_some_and(|message| message.contains("wait for it to finish")));

    host.land_next();
    land(&temp, &mut domain, &mut model, &mut recovery, &mut names);
    let (one, two) = (number(&domain, ids[0]), number(&domain, ids[1]));
    assert_eq!(
        model.message(),
        Some(format!("dispatching 2/2… · dispatched {one} to @builder").as_str())
    );
    assert!(
        saved(&temp, ids[0]).dispatch.is_some(),
        "the first landing is saved before the second lands"
    );

    host.land_next();
    land(&temp, &mut domain, &mut model, &mut recovery, &mut names);
    assert!(!model.bulk_dispatch_running());
    assert_eq!(
        model.message(),
        Some(format!("dispatched {one} to @builder, {two} to @builder").as_str())
    );
}

/// The production handoff: the launch runs on its own thread (`spawn_launches`, which
/// the system host uses), `y` returns while it is held, and the board loop's background
/// step records it once it lands, with no direct call to the landing helper.
#[test]
fn the_board_loop_records_launches_from_the_launch_thread() {
    struct HeldHost {
        release: std::sync::mpsc::Receiver<()>,
    }
    impl DispatchHost for HeldHost {
        fn is_git_repo(&mut self, _: &Path) -> Result<bool, String> {
            Ok(true)
        }
        fn resolve_base(&mut self, _: &Path) -> Result<String, String> {
            Ok("main".into())
        }
        fn create_worktree(
            &mut self,
            _: &Path,
            branch: &str,
            _: Option<&str>,
            _: &str,
        ) -> Result<CreatedWorktree, String> {
            self.release.recv().expect("released");
            Ok(CreatedWorktree {
                path: format!("/tmp/{branch}").into(),
                branch: branch.into(),
                workspace_id: "w9".into(),
                root_pane_id: "w9:p1".into(),
            })
        }
        fn root_pane(&mut self, _: &str) -> Result<String, crate::dispatch::RootPaneError> {
            Ok("w9:p1".into())
        }
        fn run_in_pane(&mut self, _: &str, _: &str) -> Result<(), String> {
            Ok(())
        }
        fn launcher_path(&self, workspace_id: &str) -> Result<PathBuf, String> {
            crate::dispatch::test_launcher_path(workspace_id)
        }
        fn write_launcher(&mut self, workspace_id: &str, _: &str) -> Result<PathBuf, String> {
            self.launcher_path(workspace_id)
        }
    }
    /// Board-thread host whose launches go to the thread like the system host's.
    struct ThreadedHost {
        release: Option<std::sync::mpsc::Receiver<()>>,
    }
    impl DispatchHost for ThreadedHost {
        fn is_git_repo(&mut self, _: &Path) -> Result<bool, String> {
            Ok(true)
        }
        fn create_worktree(
            &mut self,
            _: &Path,
            _: &str,
            _: Option<&str>,
            _: &str,
        ) -> Result<CreatedWorktree, String> {
            panic!("launches never run on the board thread")
        }
        fn root_pane(&mut self, _: &str) -> Result<String, crate::dispatch::RootPaneError> {
            unreachable!()
        }
        fn run_in_pane(&mut self, _: &str, _: &str) -> Result<(), String> {
            unreachable!()
        }
        fn begin_launches(&mut self, jobs: Vec<EligibleDispatch>) -> LaunchBatch {
            let release = self.release.take().expect("one batch");
            crate::dispatch::spawn_launches(jobs, move || HeldHost { release })
        }
        fn launcher_path(&self, workspace_id: &str) -> Result<PathBuf, String> {
            crate::dispatch::test_launcher_path(workspace_id)
        }
        fn write_launcher(&mut self, workspace_id: &str, _: &str) -> Result<PathBuf, String> {
            self.launcher_path(workspace_id)
        }
    }

    let (temp, mut domain, mut model, ids) = two_marked("bulk-thread");
    let (release, held) = std::sync::mpsc::channel();
    let mut host = ThreadedHost {
        release: Some(held),
    };
    let mut recovery = SaveRecovery::new();
    let mut names = Vec::new();
    for intent in [BoardIntent::PrimaryVerb, BoardIntent::ConfirmDispatch] {
        step(
            &temp,
            &mut domain,
            &mut model,
            intent,
            &mut recovery,
            &mut host,
            &mut names,
        );
    }
    assert_eq!(model.message(), Some("dispatching 1/2…"), "y returned");
    release.send(()).expect("release first");
    release.send(()).expect("release second");
    let deadline = std::time::Instant::now() + std::time::Duration::from_secs(10);
    while model.bulk_dispatch_running() {
        assert!(
            std::time::Instant::now() < deadline,
            "launches never landed"
        );
        super::board_background_step(
            &temp.store,
            &mut domain,
            &mut model,
            &mut recovery,
            HostKind::Herdr,
            &mut host,
            &mut |naming| names.push(naming),
        )
        .expect("background step");
        std::thread::sleep(std::time::Duration::from_millis(5));
    }
    for id in &ids {
        assert_eq!(saved(&temp, *id).status, HumanStatus::Started);
    }
    assert_eq!(names.len(), 2);
}

/// One ready task, assigned and selected, on a saved board.
fn one_assigned(label: &str) -> (Temp, DomainState, BoardModel, uuid::Uuid) {
    let temp = Temp::new(label, &["builder"]);
    let (mut domain, mut model, ids) = board(&temp, &["single job"]);
    assign(&mut domain, ids[0]);
    temp.store.reload_merge_save(&mut domain).expect("save");
    domain
        .set_status(ids[0], HumanStatus::Ready)
        .expect("ready");
    temp.store.reload_merge_save(&mut domain).expect("save");
    model.sync_from_domain(&domain);
    select(&mut domain, &mut model, ids[0]);
    (temp, domain, model, ids[0])
}

/// `ctrl+s` on one assigned task returns before its launch lands: the task is not started
/// and quit waits. Once it lands, the record and `started` save together, and `ctrl+u`
/// restores the status while the agent keeps its record.
#[test]
fn a_single_dispatch_lands_after_ctrl_s_returns_and_its_start_stays_undoable() {
    let (temp, mut domain, mut model, id) = one_assigned("single-held");
    let mut host = deferred(&temp);
    let mut recovery = SaveRecovery::new();
    let mut names = Vec::new();
    let intent = ctrl_s(&model);
    step(
        &temp,
        &mut domain,
        &mut model,
        intent,
        &mut recovery,
        &mut host,
        &mut names,
    );
    let identifier = number(&domain, id);
    assert_eq!(
        model.message(),
        Some(format!("dispatching {identifier} to @builder…").as_str())
    );
    assert!(model.bulk_dispatch_running());
    assert_eq!(
        saved(&temp, id).status,
        HumanStatus::Ready,
        "nothing landed"
    );
    assert!(saved(&temp, id).dispatch.is_none());
    assert_eq!(
        host.git_calls, 0,
        "the repository check runs with the launch"
    );

    assert!(
        !step(
            &temp,
            &mut domain,
            &mut model,
            BoardIntent::Quit,
            &mut recovery,
            &mut host,
            &mut names,
        ),
        "quit waits for the launch"
    );
    assert_eq!(
        model.message(),
        Some("a dispatch is still running · quit when it finishes")
    );

    host.land_next();
    land(&temp, &mut domain, &mut model, &mut recovery, &mut names);
    assert!(!model.bulk_dispatch_running());
    assert_eq!(
        model.message(),
        Some(format!("dispatched {identifier} to @builder").as_str())
    );
    let task = saved(&temp, id);
    assert_eq!(task.status, HumanStatus::Started);
    assert!(task.dispatch.is_some());
    assert_eq!(
        names.len(),
        1,
        "the agent is named once its record is saved"
    );
    assert!(matches!(domain.last_undo(), Some(UndoEntry::Start { .. })));

    let undo = key(&model, KeyCode::Char('u'), KeyModifiers::CONTROL);
    step(
        &temp,
        &mut domain,
        &mut model,
        undo,
        &mut recovery,
        &mut host,
        &mut names,
    );
    let task = saved(&temp, id);
    assert_eq!(task.status, HumanStatus::Ready);
    assert!(task.dispatch.is_some(), "the agent keeps its record");
}

/// The production handoff for one task: its launch runs on the launch thread, never the
/// board's, and the board loop's background step records it.
#[test]
fn a_single_dispatch_launches_off_the_board_thread() {
    struct HeldHost {
        release: std::sync::mpsc::Receiver<()>,
    }
    impl DispatchHost for HeldHost {
        fn is_git_repo(&mut self, _: &Path) -> Result<bool, String> {
            Ok(true)
        }
        fn resolve_base(&mut self, _: &Path) -> Result<String, String> {
            Ok("main".into())
        }
        fn create_worktree(
            &mut self,
            _: &Path,
            branch: &str,
            _: Option<&str>,
            _: &str,
        ) -> Result<CreatedWorktree, String> {
            self.release.recv().expect("released");
            Ok(CreatedWorktree {
                path: format!("/tmp/{branch}").into(),
                branch: branch.into(),
                workspace_id: "w9".into(),
                root_pane_id: "w9:p1".into(),
            })
        }
        fn root_pane(&mut self, _: &str) -> Result<String, crate::dispatch::RootPaneError> {
            Ok("w9:p1".into())
        }
        fn run_in_pane(&mut self, _: &str, _: &str) -> Result<(), String> {
            Ok(())
        }
        fn launcher_path(&self, workspace_id: &str) -> Result<PathBuf, String> {
            crate::dispatch::test_launcher_path(workspace_id)
        }
        fn write_launcher(&mut self, workspace_id: &str, _: &str) -> Result<PathBuf, String> {
            self.launcher_path(workspace_id)
        }
    }
    /// Panics on any git or host work on the board thread.
    struct ThreadedHost {
        release: Option<std::sync::mpsc::Receiver<()>>,
    }
    impl DispatchHost for ThreadedHost {
        fn is_git_repo(&mut self, _: &Path) -> Result<bool, String> {
            panic!("the repository check never runs on the board thread")
        }
        fn create_worktree(
            &mut self,
            _: &Path,
            _: &str,
            _: Option<&str>,
            _: &str,
        ) -> Result<CreatedWorktree, String> {
            panic!("launches never run on the board thread")
        }
        fn root_pane(&mut self, _: &str) -> Result<String, crate::dispatch::RootPaneError> {
            unreachable!()
        }
        fn run_in_pane(&mut self, _: &str, _: &str) -> Result<(), String> {
            unreachable!()
        }
        fn begin_launches(&mut self, jobs: Vec<EligibleDispatch>) -> LaunchBatch {
            let release = self.release.take().expect("one batch");
            crate::dispatch::spawn_launches(jobs, move || HeldHost { release })
        }
        fn launcher_path(&self, workspace_id: &str) -> Result<PathBuf, String> {
            crate::dispatch::test_launcher_path(workspace_id)
        }
        fn write_launcher(&mut self, workspace_id: &str, _: &str) -> Result<PathBuf, String> {
            self.launcher_path(workspace_id)
        }
    }

    let (temp, mut domain, mut model, id) = one_assigned("single-thread");
    let (release, held) = std::sync::mpsc::channel();
    let mut host = ThreadedHost {
        release: Some(held),
    };
    let mut recovery = SaveRecovery::new();
    let mut names = Vec::new();
    let intent = ctrl_s(&model);
    step(
        &temp,
        &mut domain,
        &mut model,
        intent,
        &mut recovery,
        &mut host,
        &mut names,
    );
    assert!(model.bulk_dispatch_running(), "ctrl+s returned while held");
    release.send(()).expect("release");
    let deadline = std::time::Instant::now() + std::time::Duration::from_secs(10);
    while model.bulk_dispatch_running() {
        assert!(
            std::time::Instant::now() < deadline,
            "the launch never landed"
        );
        super::board_background_step(
            &temp.store,
            &mut domain,
            &mut model,
            &mut recovery,
            HostKind::Herdr,
            &mut host,
            &mut |naming| names.push(naming),
        )
        .expect("background step");
        std::thread::sleep(std::time::Duration::from_millis(5));
    }
    assert_eq!(saved(&temp, id).status, HumanStatus::Started);
    assert!(matches!(domain.last_undo(), Some(UndoEntry::Start { .. })));
}

/// A done that releases two assigned tasks saves the done and both starts, then returns
/// before either agent launches; quit waits. As each launch lands its record is saved,
/// and the failed one goes back to ready while the done stands.
#[test]
fn released_launches_land_after_the_done_returns_and_a_failed_one_goes_back_to_ready() {
    let temp = Temp::new("released-held", &["builder"]);
    let (mut domain, mut model, ids) =
        board(&temp, &["first", "launches fine", "breaks on launch"]);
    assign(&mut domain, ids[1]);
    assign(&mut domain, ids[2]);
    temp.store.reload_merge_save(&mut domain).expect("save");
    for waiting in [ids[1], ids[2]] {
        link(
            &temp,
            &mut domain,
            &mut model,
            waiting,
            &[ids[0]],
            HumanStatus::Ready,
        );
    }
    let first = number_of(&domain, ids[0]);
    select(&mut domain, &mut model, ids[0]);
    let mut host = deferred(&temp);
    host.inner.fail_branch = Some("breaks".into());
    let mut recovery = SaveRecovery::new();
    let mut names = Vec::new();
    step(
        &temp,
        &mut domain,
        &mut model,
        BoardIntent::Complete,
        &mut recovery,
        &mut host,
        &mut names,
    );
    assert_eq!(host.inner.ran, 0, "no agent launched on the board thread");
    let message = model.message().expect("message").to_string();
    assert!(
        message.contains("dispatching to @builder…") && message.contains(&format!("T{first} done")),
        "{message}"
    );
    let disk = temp.store.load().expect("load");
    assert_eq!(status_of(&disk, ids[0]), HumanStatus::Done);
    for released in [ids[1], ids[2]] {
        assert_eq!(status_of(&disk, released), HumanStatus::Started);
        assert!(disk.get(released).expect("task").dispatch.is_none());
    }
    assert!(!step(
        &temp,
        &mut domain,
        &mut model,
        BoardIntent::Quit,
        &mut recovery,
        &mut host,
        &mut names,
    ));
    assert_eq!(
        model.message(),
        Some("a dispatch is still running · quit when it finishes")
    );

    host.land_next();
    host.land_next();
    land(&temp, &mut domain, &mut model, &mut recovery, &mut names);
    assert!(!model.bulk_dispatch_running());
    let disk = temp.store.load().expect("load");
    assert_eq!(
        status_of(&disk, ids[0]),
        HumanStatus::Done,
        "the done stands"
    );
    assert_eq!(status_of(&disk, ids[1]), HumanStatus::Started);
    assert!(disk.get(ids[1]).expect("task").dispatch.is_some());
    assert_eq!(status_of(&disk, ids[2]), HumanStatus::Ready, "rolled back");
    assert!(disk.get(ids[2]).expect("task").dispatch.is_none());
    assert_eq!(names.len(), 1, "only the launched agent is named");
    let message = model.message().expect("message");
    assert!(
        message.contains("dispatched to @builder") && message.contains("back to ready"),
        "{message}"
    );
}

/// A released launch fails after its task changed on the board: an edit still puts it
/// back to ready, a status set meanwhile stays, and the status row says which.
#[test]
fn a_released_launch_that_fails_after_an_edit_lands_against_the_task_as_it_is_now() {
    for status_set in [false, true] {
        let temp = Temp::new("released-edited", &["builder"]);
        let (mut domain, mut model, ids) = board(&temp, &["first", "second"]);
        assign(&mut domain, ids[1]);
        temp.store.reload_merge_save(&mut domain).expect("save");
        link(
            &temp,
            &mut domain,
            &mut model,
            ids[1],
            &[ids[0]],
            HumanStatus::Ready,
        );
        let second = number_of(&domain, ids[1]);
        select(&mut domain, &mut model, ids[0]);
        let mut host = deferred(&temp);
        host.inner.fail_launch = Some("herdr refused".into());
        let mut recovery = SaveRecovery::new();
        let mut names = Vec::new();
        step(
            &temp,
            &mut domain,
            &mut model,
            BoardIntent::Complete,
            &mut recovery,
            &mut host,
            &mut names,
        );
        assert!(model.bulk_dispatch_running());
        // Meanwhile, on the board.
        if status_set {
            domain
                .set_status(ids[1], HumanStatus::Blocked)
                .expect("block");
        } else {
            let scope = domain.get(ids[1]).expect("task").scope.clone();
            domain
                .edit(ids[1], "second, renamed", None, scope, None)
                .expect("rename");
        }
        temp.store.reload_merge_save(&mut domain).expect("save");
        model.sync_from_domain(&domain);

        host.land_next();
        land(&temp, &mut domain, &mut model, &mut recovery, &mut names);
        let disk = temp.store.load().expect("load");
        let message = model.message().expect("message").to_string();
        if status_set {
            assert_eq!(status_of(&disk, ids[1]), HumanStatus::Blocked);
            assert!(
                message.contains(&format!("T{second} not launched: ")),
                "{message}"
            );
        } else {
            assert_eq!(status_of(&disk, ids[1]), HumanStatus::Ready);
            assert!(
                message.contains(&format!("T{second} back to ready: ")),
                "{message}"
            );
        }
    }
}

/// The store cannot be read when a launch lands: the board stays up, the launch goes to
/// save recovery, a later landing waits on the batch, and Retry saves both and shows the
/// batch outcome.
// A read-only store needs Unix permissions.
#[cfg(unix)]
#[test]
fn a_store_failure_while_launches_land_goes_to_recovery_and_retry_keeps_them() {
    let (temp, mut domain, mut model, ids) = two_marked("bulk-read-fail");
    let mut host = deferred(&temp);
    let mut recovery = SaveRecovery::new();
    let mut names = Vec::new();
    for intent in [BoardIntent::PrimaryVerb, BoardIntent::ConfirmDispatch] {
        step(
            &temp,
            &mut domain,
            &mut model,
            intent,
            &mut recovery,
            &mut host,
            &mut names,
        );
    }
    host.land_next();
    let file = temp.dir.join("tsk.json");
    std::fs::set_permissions(&file, std::fs::Permissions::from_mode(0o000))
        .expect("make the store unreadable");
    land(&temp, &mut domain, &mut model, &mut recovery, &mut names);
    assert!(recovery.is_pending(), "the failure goes to save recovery");
    assert_eq!(model.input_mode(), BoardInputMode::SaveRecovery);
    assert!(
        names.is_empty(),
        "no agent is named before its record is saved"
    );
    std::fs::set_permissions(&file, std::fs::Permissions::from_mode(0o600))
        .expect("restore the store");

    // The second landing waits on the batch while recovery is unresolved.
    host.land_next();
    land(&temp, &mut domain, &mut model, &mut recovery, &mut names);
    assert_eq!(host.batch().taken(), 1, "the second outcome stays queued");

    step(
        &temp,
        &mut domain,
        &mut model,
        BoardIntent::RetrySave,
        &mut recovery,
        &mut host,
        &mut names,
    );
    assert!(!recovery.is_pending());
    land(&temp, &mut domain, &mut model, &mut recovery, &mut names);
    for id in &ids {
        let saved = saved(&temp, *id);
        assert!(saved.dispatch.is_some());
        assert_eq!(saved.status, HumanStatus::Started);
    }
    assert_eq!(names.len(), 2);
    let (one, two) = (number(&domain, ids[0]), number(&domain, ids[1]));
    assert!(!model.bulk_dispatch_running());
    assert_eq!(
        model.message(),
        Some(format!("dispatched {one} to @builder, {two} to @builder").as_str()),
        "the batch outcome survives Retry"
    );
}

/// Cancel on a failed landing save discards the record, so the outcome says the agent
/// launched without one and where it runs, never that it was dispatched.
// A read-only store needs Unix permissions.
#[cfg(unix)]
#[test]
fn cancelling_a_failed_landing_save_reports_the_launch_as_not_recorded() {
    let (temp, mut domain, mut model, ids) = two_marked("bulk-cancel");
    let mut host = deferred(&temp);
    let mut recovery = SaveRecovery::new();
    let mut names = Vec::new();
    for intent in [BoardIntent::PrimaryVerb, BoardIntent::ConfirmDispatch] {
        step(
            &temp,
            &mut domain,
            &mut model,
            intent,
            &mut recovery,
            &mut host,
            &mut names,
        );
    }
    host.land_next();
    std::fs::set_permissions(&temp.dir, std::fs::Permissions::from_mode(0o555))
        .expect("make the state dir read-only");
    land(&temp, &mut domain, &mut model, &mut recovery, &mut names);
    std::fs::set_permissions(&temp.dir, std::fs::Permissions::from_mode(0o755))
        .expect("restore the state dir");
    assert!(recovery.is_pending());
    step(
        &temp,
        &mut domain,
        &mut model,
        BoardIntent::CancelSave,
        &mut recovery,
        &mut host,
        &mut names,
    );
    assert!(!recovery.is_pending());

    host.land_next();
    land(&temp, &mut domain, &mut model, &mut recovery, &mut names);
    let (one, two) = (number(&domain, ids[0]), number(&domain, ids[1]));
    assert!(
        saved(&temp, ids[0]).dispatch.is_none(),
        "the record was discarded"
    );
    assert!(saved(&temp, ids[1]).dispatch.is_some());
    assert_eq!(
        model.message(),
        Some(
            format!(
                "dispatched {two} to @builder · launched but not recorded: {one} \
                 (agent running in workspace w1)"
            )
            .as_str()
        )
    );
    assert_eq!(names.len(), 1, "only the recorded launch names its agent");
}

/// A task dispatched elsewhere between `y` and its landing keeps that record; a task
/// dispatched elsewhere while the card was open is not launched again.
#[test]
fn launches_never_overwrite_a_dispatch_made_meanwhile() {
    let (temp, mut domain, mut model, ids) = two_marked("bulk-meanwhile");
    let mut host = deferred(&temp);
    let mut recovery = SaveRecovery::new();
    let mut names = Vec::new();
    step(
        &temp,
        &mut domain,
        &mut model,
        BoardIntent::PrimaryVerb,
        &mut recovery,
        &mut host,
        &mut names,
    );
    // Another board dispatches the second task while the card is open.
    let mut other = temp.store.load().expect("load");
    other
        .record_dispatch(ids[1], earlier_dispatch())
        .expect("dispatch elsewhere");
    temp.store
        .reload_merge_save(&mut other)
        .expect("save elsewhere");
    step(
        &temp,
        &mut domain,
        &mut model,
        BoardIntent::ConfirmDispatch,
        &mut recovery,
        &mut host,
        &mut names,
    );
    assert_eq!(
        host.batch.as_ref().expect("started").1.len(),
        1,
        "the recheck at y drops it"
    );
    // And the first one while its launch is in flight, by a tsk too old to claim it first.
    host.land_next();
    let mut other = temp.store.load().expect("load");
    other
        .record_dispatch(ids[0], earlier_dispatch())
        .expect("dispatch elsewhere");
    temp.store
        .reload_merge_save(&mut other)
        .expect("save elsewhere");
    land(&temp, &mut domain, &mut model, &mut recovery, &mut names);

    for id in &ids {
        assert_eq!(
            saved(&temp, *id).dispatch.expect("record").worktree,
            "/tmp/tsk-bulk-dispatch-earlier",
            "the earlier record stays"
        );
    }
    let (one, two) = (number(&domain, ids[0]), number(&domain, ids[1]));
    let message = model.message().expect("outcome");
    assert!(
        message.contains(&format!("{one} failed: launched in"))
            && message.contains("dispatched elsewhere meanwhile")
            && message.contains(&format!(
                "{two} failed: already dispatched (use dispatch again)"
            )),
        "{message}"
    );
    assert!(names.is_empty());
}

/// Tasks wait in the batch until their turn. One dispatched elsewhere by then, or being launched
/// there right now, gets no second agent.
#[test]
fn a_waiting_launch_never_starts_on_a_task_another_process_has() {
    let (temp, mut domain, mut model, ids) = two_marked("bulk-waiting");
    let mut host = deferred(&temp);
    let mut recovery = SaveRecovery::new();
    let mut names = Vec::new();
    for intent in [BoardIntent::PrimaryVerb, BoardIntent::ConfirmDispatch] {
        step(
            &temp,
            &mut domain,
            &mut model,
            intent,
            &mut recovery,
            &mut host,
            &mut names,
        );
    }
    let mut other = temp.store.load().expect("load");
    other
        .record_dispatch(ids[0], earlier_dispatch())
        .expect("dispatch elsewhere");
    temp.store
        .reload_merge_save(&mut other)
        .expect("save elsewhere");
    let (claim, _) = dispatch::LaunchClaim::take(temp.store.path(), ids[1]).expect("claim");
    host.land_next();
    host.land_next();
    land(&temp, &mut domain, &mut model, &mut recovery, &mut names);
    drop(claim);

    assert_eq!((host.inner.launched, host.inner.ran), (0, 0));
    assert_eq!(saved(&temp, ids[1]).dispatch, None);
    let (one, two) = (number(&domain, ids[0]), number(&domain, ids[1]));
    let message = model.message().expect("outcome");
    assert!(
        message.contains(&format!(
            "{one} failed: already dispatched (use dispatch again)"
        )) && message.contains(&format!("{two} failed: already being dispatched")),
        "{message}"
    );
}

/// A task the human marked done while its launch was in flight gets the record but
/// keeps done, and the outcome says so.
#[test]
fn a_landing_keeps_a_status_the_human_changed_meanwhile() {
    let (temp, mut domain, mut model, ids) = two_marked("bulk-done-meanwhile");
    let mut host = deferred(&temp);
    let mut recovery = SaveRecovery::new();
    let mut names = Vec::new();
    for intent in [BoardIntent::PrimaryVerb, BoardIntent::ConfirmDispatch] {
        step(
            &temp,
            &mut domain,
            &mut model,
            intent,
            &mut recovery,
            &mut host,
            &mut names,
        );
    }
    host.land_next();
    let mut other = temp.store.load().expect("load");
    other
        .set_status(ids[0], HumanStatus::Done)
        .expect("done elsewhere");
    temp.store
        .reload_merge_save(&mut other)
        .expect("save elsewhere");
    host.land_next();
    land(&temp, &mut domain, &mut model, &mut recovery, &mut names);

    let first = saved(&temp, ids[0]);
    assert_eq!(first.status, HumanStatus::Done, "the human's status wins");
    assert!(
        first.dispatch.is_some(),
        "the running agent is still recorded"
    );
    assert_eq!(saved(&temp, ids[1]).status, HumanStatus::Started);
    let one = number(&domain, ids[0]);
    assert!(
        model.message().is_some_and(
            |message| message.contains(&format!("{one} kept done (changed meanwhile)"))
        ),
        "{:?}",
        model.message()
    );
}

/// A Projects overview whose preview seat (on `/repos/app`) has two assigned tasks marked.
fn preview_board(label: &str) -> (Temp, DomainState, BoardModel, [uuid::Uuid; 2]) {
    let temp = Temp::new(label, &["builder"]);
    let mut domain = DomainState::new();
    let mut create = |title: &str, path: &str| {
        let id = domain
            .create(
                title,
                None,
                TaskScope::Project { path: path.into() },
                ProvenanceOrigin::Manual,
                None,
            )
            .expect("create");
        domain.assign(id, Some("builder".into())).expect("assign");
        id
    };
    let ids = [
        create("preview one", "/repos/app"),
        create("preview two", "/repos/app"),
    ];
    create("elsewhere", "/repos/zzz");
    temp.store.reload_merge_save(&mut domain).expect("save");
    let mut model = BoardModel::from_domain(&domain, None);
    model.set_agent_profiles(&temp.profiles());
    apply_intent(
        &mut domain,
        &mut model,
        BoardIntent::SelectNavTab(crate::ui::queue::NavTab::Projects),
        None,
    )
    .expect("projects");
    for _ in 0..2 {
        apply_intent(&mut domain, &mut model, BoardIntent::StageRight, None).expect("stage right");
    }
    let seat = model.preview_seat_mut().expect("preview seat");
    assert_eq!(
        seat.active_project().map(|path| path.to_path_buf()),
        Some(std::path::PathBuf::from("/repos/app"))
    );
    seat.set_agent_profiles(&temp.profiles());
    marked(&mut domain, seat, &temp, &ids);
    (temp, domain, model, ids)
}

/// A batch started in the Projects preview outlives that preview: rebinding it to
/// another project or dropping it leaves the batch landing on the outer board.
#[test]
fn a_bulk_dispatch_started_in_the_project_preview_outlives_it() {
    let (temp, mut domain, mut model, ids) = preview_board("bulk-preview");
    let mut host = deferred(&temp);
    let mut recovery = SaveRecovery::new();
    let mut names = Vec::new();
    for intent in [BoardIntent::PrimaryVerb, BoardIntent::ConfirmDispatch] {
        step(
            &temp,
            &mut domain,
            model.preview_seat_mut().expect("seat"),
            intent,
            &mut recovery,
            &mut host,
            &mut names,
        );
    }
    assert!(model.bulk_dispatch_running());

    // Back to the index, onto the other project: the preview is rebound, then dropped.
    apply_intent(&mut domain, &mut model, BoardIntent::StageLeft, None).expect("stage left");
    apply_intent(&mut domain, &mut model, BoardIntent::SelectNext, None).expect("next project");
    model.bind_project_preview();
    model.drop_project_preview();
    assert!(model.right_seat().is_none());
    assert!(
        model.bulk_dispatch_running(),
        "the outer board keeps the batch"
    );

    host.land_next();
    host.land_next();
    land(&temp, &mut domain, &mut model, &mut recovery, &mut names);
    for id in ids {
        assert!(saved(&temp, id).dispatch.is_some());
    }
    assert!(!model.bulk_dispatch_running());
    assert!(model
        .message()
        .is_some_and(|message| message.starts_with("dispatched")));
}
/// Wait for a background result, failing rather than hanging.
fn eventually<T>(mut poll: impl FnMut() -> Option<T>) -> T {
    let deadline = std::time::Instant::now() + std::time::Duration::from_secs(20);
    loop {
        if let Some(value) = poll() {
            return value;
        }
        assert!(
            std::time::Instant::now() < deadline,
            "background work never landed"
        );
        std::thread::sleep(std::time::Duration::from_millis(5));
    }
}

/// A landing whose save fails while the human has a task edit open (a typed title,
/// then the assignee field) never takes that form over: Retry and Cancel both leave the
/// form, its focus, and its draft exactly as they were.
// A read-only store needs Unix permissions.
#[cfg(unix)]
#[test]
fn a_landing_save_failure_never_closes_an_open_task_edit() {
    for retry in [true, false] {
        let (temp, mut domain, mut model, ids) = two_marked("bulk-open-form");
        let mut host = deferred(&temp);
        let mut recovery = SaveRecovery::new();
        let mut names = Vec::new();
        for intent in [BoardIntent::PrimaryVerb, BoardIntent::ConfirmDispatch] {
            step(
                &temp,
                &mut domain,
                &mut model,
                intent,
                &mut recovery,
                &mut host,
                &mut names,
            );
        }
        select(&mut domain, &mut model, ids[1]);
        for intent in [
            BoardIntent::OpenTaskPage,
            BoardIntent::BeginEditTitle,
            BoardIntent::EditInsertText(" draft".into()),
            BoardIntent::FocusFormField(crate::ui::capture::CaptureField::Assignee),
        ] {
            apply_intent(&mut domain, &mut model, intent, None).expect("edit");
        }
        let mode = model.input_mode();
        assert_eq!(
            model.form_focus(),
            Some(crate::ui::capture::CaptureField::Assignee)
        );
        assert!(model.task_session_dirty());

        host.land_next();
        std::fs::set_permissions(&temp.dir, std::fs::Permissions::from_mode(0o555))
            .expect("make the state dir read-only");
        land(&temp, &mut domain, &mut model, &mut recovery, &mut names);
        std::fs::set_permissions(&temp.dir, std::fs::Permissions::from_mode(0o755))
            .expect("restore the state dir");
        assert!(recovery.is_pending());
        assert_eq!(model.input_mode(), BoardInputMode::SaveRecovery);
        let answer = if retry {
            BoardIntent::RetrySave
        } else {
            BoardIntent::CancelSave
        };
        step(
            &temp,
            &mut domain,
            &mut model,
            answer,
            &mut recovery,
            &mut host,
            &mut names,
        );
        assert!(!recovery.is_pending());

        assert_eq!(
            model.input_mode(),
            mode,
            "retry {retry}: the field stays open"
        );
        assert_eq!(
            model.form_focus(),
            Some(crate::ui::capture::CaptureField::Assignee),
            "retry {retry}"
        );
        assert!(
            model.task_session_dirty(),
            "retry {retry}: the draft survives"
        );
        apply_intent(&mut domain, &mut model, BoardIntent::BeginEditTitle, None)
            .expect("back to the title");
        assert_eq!(model.edit_buffer(), "second job draft", "retry {retry}");
        assert_eq!(
            saved(&temp, ids[0]).dispatch.is_some(),
            retry,
            "retry {retry}: the landing's record follows the answer"
        );
    }
}

/// With launches outstanding, a store that cannot be read refuses a mutating key on the
/// status row and a second dispatch is refused before any read: the board never exits,
/// and the launches still land once the store is back.
// A read-only store needs Unix permissions.
#[cfg(unix)]
#[test]
fn an_unreadable_store_during_a_batch_never_exits_the_board() {
    let (temp, mut domain, mut model, ids) = two_marked("bulk-unreadable");
    let mut host = deferred(&temp);
    let mut recovery = SaveRecovery::new();
    let mut names = Vec::new();
    for intent in [BoardIntent::PrimaryVerb, BoardIntent::ConfirmDispatch] {
        step(
            &temp,
            &mut domain,
            &mut model,
            intent,
            &mut recovery,
            &mut host,
            &mut names,
        );
    }
    select(&mut domain, &mut model, ids[0]);
    let file = temp.dir.join("tsk.json");
    std::fs::set_permissions(&file, std::fs::Permissions::from_mode(0o000))
        .expect("make the store unreadable");
    assert!(!step(
        &temp,
        &mut domain,
        &mut model,
        BoardIntent::SetStatus(HumanStatus::Blocked),
        &mut recovery,
        &mut host,
        &mut names,
    ));
    assert!(
        model
            .message()
            .is_some_and(|message| message.starts_with("can't read the task store")
                && message.contains("nothing changed")),
        "{:?}",
        model.message()
    );
    assert!(!step(
        &temp,
        &mut domain,
        &mut model,
        BoardIntent::DispatchAgain,
        &mut recovery,
        &mut host,
        &mut names,
    ));
    assert!(model
        .message()
        .is_some_and(|message| message.contains("wait for it to finish")));
    std::fs::set_permissions(&file, std::fs::Permissions::from_mode(0o600))
        .expect("restore the store");

    host.land_next();
    host.land_next();
    land(&temp, &mut domain, &mut model, &mut recovery, &mut names);
    for id in &ids {
        assert_eq!(saved(&temp, *id).status, HumanStatus::Started);
    }
}

/// Blocking and unblocking a task while its launch is in flight leaves the value where
/// it was, but it is still a newer human decision: the landing records the agent and
/// keeps ready.
#[test]
fn a_status_round_trip_during_the_launch_still_keeps_the_humans_status() {
    let (temp, mut domain, mut model, ids) = two_marked("bulk-aba");
    let mut other = temp.store.load().expect("load");
    other.set_status(ids[0], HumanStatus::Ready).expect("ready");
    temp.store.reload_merge_save(&mut other).expect("save");
    let mut host = deferred(&temp);
    let mut recovery = SaveRecovery::new();
    let mut names = Vec::new();
    for intent in [BoardIntent::PrimaryVerb, BoardIntent::ConfirmDispatch] {
        step(
            &temp,
            &mut domain,
            &mut model,
            intent,
            &mut recovery,
            &mut host,
            &mut names,
        );
    }
    for status in [HumanStatus::Blocked, HumanStatus::Ready] {
        let mut other = temp.store.load().expect("load");
        other.set_status(ids[0], status).expect("status");
        temp.store.reload_merge_save(&mut other).expect("save");
    }
    host.land_next();
    host.land_next();
    land(&temp, &mut domain, &mut model, &mut recovery, &mut names);

    let first = saved(&temp, ids[0]);
    assert_eq!(
        first.status,
        HumanStatus::Ready,
        "the round trip is respected"
    );
    assert!(first.dispatch.is_some());
    assert_eq!(saved(&temp, ids[1]).status, HumanStatus::Started);
    let one = number(&domain, ids[0]);
    assert!(
        model.message().is_some_and(
            |message| message.contains(&format!("{one} kept ready (changed meanwhile)"))
        ),
        "{:?}",
        model.message()
    );
}

/// The system host's git checks and launches run on a thread of their own, never the
/// board thread (they would freeze the board on slow git or Herdr).
#[test]
fn the_system_host_checks_and_launches_off_the_board_thread() {
    use crate::dispatch::{thread_probe, DispatchError, SystemDispatchHost};
    let temp = Temp::new("bulk-system", &["builder"]);
    let project = temp.dir.join("not-a-repo");
    std::fs::create_dir_all(&project).expect("project dir");
    let mut domain = DomainState::new();
    let id = domain
        .create(
            "system host",
            None,
            TaskScope::Project {
                path: project.to_string_lossy().into(),
            },
            ProvenanceOrigin::Manual,
            None,
        )
        .expect("task");
    domain.assign(id, Some("builder".into())).expect("assign");
    temp.store
        .reload_merge_save(&mut domain)
        .expect("number the task");
    let eligible = crate::dispatch::check_task(&domain, id, &temp.profiles(), HostKind::Herdr)
        .expect("eligible before the git check");
    let board_thread = std::thread::current().id();
    let mut host = SystemDispatchHost::in_state_dir(temp.dir.join("host-state"));
    crate::git_base::stretch_default_deadlines_for_tests();

    let checks = host.begin_git_checks(vec![project.clone()]);
    let results = eventually(|| checks.take());
    assert_eq!(results.get(&project), Some(&false));

    let batch = host.begin_launches(vec![eligible]);
    let landed = eventually(|| {
        let landed = batch.take_landed();
        (!landed.is_empty()).then_some(landed)
    });
    assert!(matches!(landed[0].1, Err(DispatchError::NeedsGitProject)));

    let threads = thread_probe::threads(&project);
    assert_eq!(threads.len(), 2, "one git check and one launch ran");
    assert!(
        threads.iter().all(|thread| *thread != board_thread),
        "the system host ran bulk work on the board thread"
    );
}

/// The board frame delivers a landed git check to the card: a set outside any git
/// repository closes with the refusal, with no direct poll by the test.
#[test]
fn the_board_frame_delivers_the_cards_git_check() {
    let (temp, mut domain, mut model, _ids) = two_marked("bulk-frame");
    let mut host = deferred(&temp);
    let mut recovery = SaveRecovery::new();
    step(
        &temp,
        &mut domain,
        &mut model,
        BoardIntent::PrimaryVerb,
        &mut recovery,
        &mut host,
        &mut Vec::new(),
    );
    let (checks, _) = host.checks.take().expect("checks started");
    checks.finish(
        [(std::path::PathBuf::from(PROJECT), false)]
            .into_iter()
            .collect(),
    );
    super::board_frame(&mut model, |_| Ok(()), |_| Ok(false), false).expect("frame");
    assert!(model.dispatch_prompt().is_none());
    assert_eq!(
        model.message(),
        Some("nothing to dispatch: not a project in a git repo")
    );
}

/// The board loop's background step delivers the git check to a card opened in the
/// Projects preview, from the outer board.
#[test]
fn the_background_step_delivers_a_preview_cards_git_check() {
    let (temp, mut domain, mut model, ids) = preview_board("bulk-preview-check");
    let mut host = deferred(&temp);
    let mut recovery = SaveRecovery::new();
    step(
        &temp,
        &mut domain,
        model.preview_seat_mut().expect("seat"),
        BoardIntent::PrimaryVerb,
        &mut recovery,
        &mut host,
        &mut Vec::new(),
    );
    let seat_prompt = |model: &mut BoardModel| {
        model
            .preview_seat_mut()
            .expect("seat")
            .dispatch_prompt()
            .cloned()
            .expect("card")
    };
    assert!(seat_prompt(&mut model).checking());
    let (checks, _) = host.checks.take().expect("checks started");
    checks.finish(
        [(std::path::PathBuf::from("/repos/app"), true)]
            .into_iter()
            .collect(),
    );
    super::board_background_step(
        &temp.store,
        &mut domain,
        &mut model,
        &mut recovery,
        HostKind::Herdr,
        &mut host,
        &mut |_| {},
    )
    .expect("background step");
    let prompt = seat_prompt(&mut model);
    assert!(!prompt.checking(), "the check reached the preview's card");
    assert_eq!(
        prompt
            .launch
            .iter()
            .map(|eligible| eligible.id)
            .collect::<Vec<_>>(),
        ids
    );
}

/// Both single-task board dispatch and marked-set bulk dispatch keep `[dispatch]` and
/// `[project]` from one `ConfigDocument` snapshot while the launch sits deferred off the
/// event loop.
#[test]
fn board_single_and_bulk_launches_keep_one_config_snapshot_while_deferred() {
    let write_initial = |temp: &Temp| {
        std::fs::write(
            temp.store.path().join("config.toml"),
            "[dispatch]\npull_request = \"off\"\n\
             [agent.builder]\ncommand = [\"builder\"]\n",
        )
        .expect("initial config");
    };
    let move_off_to_project = |temp: &Temp| {
        std::fs::write(
            temp.store.path().join("config.toml"),
            format!(
                "[project.\"{PROJECT}\"]\npull_request = \"off\"\n\
                 [agent.builder]\ncommand = [\"builder\"]\n"
            ),
        )
        .expect("moved config");
    };

    // 1. Single board dispatch (`src/app/dispatch_flow/mod.rs`).
    {
        let temp = Temp::new("single-snapshot", &["builder"]);
        write_initial(&temp);
        let (mut domain, mut model, ids) = board(&temp, &["single job"]);
        assign(&mut domain, ids[0]);
        temp.store.reload_merge_save(&mut domain).expect("save");
        model.sync_from_domain(&domain);
        select(&mut domain, &mut model, ids[0]);

        let mut host = deferred(&temp);
        let mut recovery = SaveRecovery::new();
        let mut names = Vec::new();
        step(
            &temp,
            &mut domain,
            &mut model,
            BoardIntent::PrimaryVerb,
            &mut recovery,
            &mut host,
            &mut names,
        );
        assert!(host.batch.is_some(), "single launch should be deferred");
        move_off_to_project(&temp);
        host.land_next();
        land(&temp, &mut domain, &mut model, &mut recovery, &mut names);

        let task = saved(&temp, ids[0]);
        let prompt = task
            .dispatch
            .as_ref()
            .and_then(|record| record.argv.last())
            .expect("single prompt");
        assert!(
            prompt.contains("Do not push it or open a pull request"),
            "single board launch must keep commit-only snapshot:\n{prompt}"
        );
    }

    // 2. Marked bulk board dispatch (`src/app/dispatch_flow/bulk.rs`).
    {
        let (temp, mut domain, mut model, ids) = two_marked("bulk-snapshot");
        write_initial(&temp);
        let mut host = deferred(&temp);
        let mut recovery = SaveRecovery::new();
        let mut names = Vec::new();
        step(
            &temp,
            &mut domain,
            &mut model,
            BoardIntent::PrimaryVerb,
            &mut recovery,
            &mut host,
            &mut names,
        );
        let (checks, _) = host.checks.take().expect("git checks started");
        checks.finish(
            [(std::path::PathBuf::from(PROJECT), true)]
                .into_iter()
                .collect(),
        );
        super::board_background_step(
            &temp.store,
            &mut domain,
            &mut model,
            &mut recovery,
            HostKind::Herdr,
            &mut host,
            &mut |_| {},
        )
        .expect("background step");
        step(
            &temp,
            &mut domain,
            &mut model,
            BoardIntent::ConfirmDispatch,
            &mut recovery,
            &mut host,
            &mut names,
        );
        assert!(host.batch.is_some(), "bulk launches should be deferred");
        move_off_to_project(&temp);
        host.land_next();
        host.land_next();
        land(&temp, &mut domain, &mut model, &mut recovery, &mut names);

        for id in ids {
            let task = saved(&temp, id);
            let prompt = task
                .dispatch
                .as_ref()
                .and_then(|record| record.argv.last())
                .expect("bulk prompt");
            assert!(
                prompt.contains("Do not push it or open a pull request"),
                "bulk board launch must keep commit-only snapshot:\n{prompt}"
            );
        }
    }
}

/// If `[dispatch]` was invalid when a board launch was prepared and `config.toml` is repaired
/// while the launch sits deferred (moving `pull_request = "off"` into `[project]`), the launch
/// must fail with `agent-config` instead of reloading disk and mixing two revisions into a PR prompt.
#[test]
fn board_single_and_bulk_launches_preserve_invalid_dispatch_snapshot_if_repaired_while_deferred() {
    let write_invalid = |temp: &Temp| {
        std::fs::write(
            temp.store.path().join("config.toml"),
            "[dispatch]\npull_request = \"never\"\n\
             [agent.builder]\ncommand = [\"builder\"]\n",
        )
        .expect("invalid config");
    };
    let repair_to_project_off = |temp: &Temp| {
        std::fs::write(
            temp.store.path().join("config.toml"),
            format!(
                "[project.\"{PROJECT}\"]\npull_request = \"off\"\n\
                 [agent.builder]\ncommand = [\"builder\"]\n"
            ),
        )
        .expect("repaired config");
    };

    // 1. Single board dispatch (`src/app/dispatch_flow/mod.rs`).
    {
        let temp = Temp::new("single-invalid-repair", &["builder"]);
        write_invalid(&temp);
        let (mut domain, mut model, ids) = board(&temp, &["single job"]);
        assign(&mut domain, ids[0]);
        temp.store.reload_merge_save(&mut domain).expect("save");
        model.sync_from_domain(&domain);
        select(&mut domain, &mut model, ids[0]);

        let mut host = deferred(&temp);
        let mut recovery = SaveRecovery::new();
        let mut names = Vec::new();
        step(
            &temp,
            &mut domain,
            &mut model,
            BoardIntent::PrimaryVerb,
            &mut recovery,
            &mut host,
            &mut names,
        );
        assert!(host.batch.is_some(), "single launch should be deferred");
        repair_to_project_off(&temp);
        host.land_next();
        land(&temp, &mut domain, &mut model, &mut recovery, &mut names);

        let task = saved(&temp, ids[0]);
        assert!(
            task.dispatch.is_none(),
            "captured invalid [dispatch] must refuse rather than launching from mixed revisions"
        );
        assert!(
            model
                .message()
                .is_some_and(|msg| msg.contains("pull_request")),
            "unexpected status message: {:?}",
            model.message()
        );
    }

    // 2. Marked bulk board dispatch (`src/app/dispatch_flow/bulk.rs`).
    {
        let (temp, mut domain, mut model, ids) = two_marked("bulk-invalid-repair");
        write_invalid(&temp);
        let mut host = deferred(&temp);
        let mut recovery = SaveRecovery::new();
        let mut names = Vec::new();
        step(
            &temp,
            &mut domain,
            &mut model,
            BoardIntent::PrimaryVerb,
            &mut recovery,
            &mut host,
            &mut names,
        );
        let (checks, _) = host.checks.take().expect("git checks started");
        checks.finish(
            [(std::path::PathBuf::from(PROJECT), true)]
                .into_iter()
                .collect(),
        );
        super::board_background_step(
            &temp.store,
            &mut domain,
            &mut model,
            &mut recovery,
            HostKind::Herdr,
            &mut host,
            &mut |_| {},
        )
        .expect("background step");
        step(
            &temp,
            &mut domain,
            &mut model,
            BoardIntent::ConfirmDispatch,
            &mut recovery,
            &mut host,
            &mut names,
        );
        assert!(host.batch.is_some(), "bulk launches should be deferred");
        repair_to_project_off(&temp);
        host.land_next();
        host.land_next();
        land(&temp, &mut domain, &mut model, &mut recovery, &mut names);

        for id in ids {
            let task = saved(&temp, id);
            assert!(
                task.dispatch.is_none(),
                "bulk launch must refuse with captured agent-config error"
            );
        }
        assert!(
            model
                .message()
                .is_some_and(|msg| msg.contains("pull_request")),
            "unexpected status message: {:?}",
            model.message()
        );
    }
}

/// A board start goes where `checkout` said as it was asked for, for one task and for a marked set,
/// where the project folder takes the first and the others say why they did not launch.
#[test]
fn board_launches_work_in_the_project_folder_when_the_settings_say_so() {
    let write = |temp: &Temp, checkout: &str| {
        let config = format!(
            "[dispatch]\ncheckout = \"{checkout}\"\n[agent.builder]\ncommand = [\"builder\"]\n"
        );
        std::fs::write(temp.store.path().join("config.toml"), config).expect("config");
    };
    let place = |temp: &Temp, id| saved(temp, id).dispatch.map(|record| record.worktree);
    for (asked, by_then) in [("branch", "worktree"), ("worktree", "branch")] {
        let temp = Temp::new("single-checkout", &["builder"]);
        write(&temp, asked);
        let (mut domain, mut model, ids) = board(&temp, &["single job"]);
        assign(&mut domain, ids[0]);
        temp.store.reload_merge_save(&mut domain).expect("save");
        model.sync_from_domain(&domain);
        select(&mut domain, &mut model, ids[0]);
        let (mut host, mut recovery) = (deferred(&temp), SaveRecovery::new());
        let mut names = Vec::new();
        let start = BoardIntent::PrimaryVerb;
        step(
            &temp,
            &mut domain,
            &mut model,
            start,
            &mut recovery,
            &mut host,
            &mut names,
        );
        write(&temp, by_then);
        host.land_next();
        land(&temp, &mut domain, &mut model, &mut recovery, &mut names);
        let worktree = place(&temp, ids[0]).expect("launched");
        assert_eq!(
            worktree == PROJECT,
            asked == "branch",
            "{asked}: {worktree}"
        );
    }

    let (temp, mut domain, mut model, ids) = two_marked("bulk-checkout");
    write(&temp, "branch");
    let mut host = fake_host(&temp);
    for intent in [BoardIntent::PrimaryVerb, BoardIntent::ConfirmDispatch] {
        handle(&temp, &mut domain, &mut model, intent, &mut host);
    }
    assert_eq!(place(&temp, ids[0]).as_deref(), Some(PROJECT));
    assert_eq!((place(&temp, ids[1]), host.launched), (None, 0));
    let painted = frame_text(&model, Rect::new(0, 0, 100, 30));
    assert!(painted.contains("tsk/t1-first-job is there"), "{painted}");
}
