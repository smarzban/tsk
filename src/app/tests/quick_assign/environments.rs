//! Starting tasks of a project that is on other machines.

use super::bulk_dispatch::{deferred, marked};
use super::*;
use crate::dispatch::exec::{
    Connector, ExecutionRouter, LinkError, Linked, OwnerApprovals, METHODS,
};
use crate::dispatch::{FoundAgent, PaneAgent, RootPaneError};
use crate::domain::{
    ApprovedAction, Brief, CleanupOutcome, Dispatch, DomainError, EnvId, SignedManifest,
};
use crate::transport::{connect, Handler, Hello, Peer, RefuseAll, RpcError, Streams};

fn env(id: &str) -> EnvId {
    EnvId::parse(id).expect("id")
}

/// Saved tasks of `train`, which is on `vps` and `gpu` and not here, each assigned. Nothing in
/// its record says which one is meant.
fn everywhere(temp: &Temp, titles: &[&str]) -> (DomainState, BoardModel, Vec<uuid::Uuid>) {
    let mut domain = DomainState::new();
    let (vps, gpu) = (env("vps-1"), env("gpu-2"));
    domain.register_environment(&vps, "vps").expect("env");
    domain.register_environment(&gpu, "gpu").expect("env");
    domain
        .register_environment(&env("nas-3"), "nas")
        .expect("env");
    let path = crate::scope::remote_project_key(&gpu, "/mnt/train").expect("key");
    let checkout = domain.add_checkout(&path, Some(&vps), "/srv/train");
    checkout.expect("checkout");
    let mut ids = Vec::new();
    for title in titles {
        let scope = TaskScope::Project { path: path.clone() };
        let origin = ProvenanceOrigin::Manual;
        let assignee = Some("builder".into());
        let id = domain.create_assigned(title, None, scope, origin, None, assignee);
        ids.push(id.expect("task"));
    }
    temp.store.reload_merge_save(&mut domain).expect("save");
    let mut model = BoardModel::from_domain(&domain, None);
    model.set_selected_project(Some(PathBuf::from(&path)));
    model.set_agent_profiles(&temp.profiles());
    (domain, model, ids)
}

/// One key or intent, through the real boundary.
fn act(
    temp: &Temp,
    (domain, model): (&mut DomainState, &mut BoardModel),
    recovery: &mut SaveRecovery<DomainState>,
    host: &mut impl DispatchHost,
    intent: BoardIntent,
) {
    let kind = HostKind::Herdr;
    let store = &temp.store;
    handle_board_intent_with_host(
        store,
        domain,
        model,
        intent,
        recovery,
        false,
        kind,
        host,
        &mut |_| (),
    )
    .expect("intent");
}

fn options(model: &BoardModel) -> Vec<String> {
    let options = model.visible_list_picker_options();
    options
        .into_iter()
        .map(|(_, option)| option.label)
        .collect()
}

#[test]
fn a_start_that_could_go_to_two_machines_asks_and_goes_on_with_the_answer() {
    let temp = Temp::new("env-ask", &["builder"]);
    let (mut domain, mut model, ids) = everywhere(&temp, &["train it"]);
    let mut host = deferred(&temp);
    let mut recovery = SaveRecovery::new();
    select(&mut domain, &mut model, ids[0]);
    let mut act = |domain: &mut DomainState, model: &mut BoardModel, host: &mut _, intent| {
        act(&temp, (domain, model), &mut recovery, host, intent);
    };
    act(&mut domain, &mut model, &mut host, BoardIntent::PrimaryVerb);
    assert_eq!(model.list_picker_kind(), Some(ListPickerKind::Env));
    // Only where the project is, and no default: there is none.
    assert_eq!(options(&model), ["gpu", "vps"]);
    assert!(host.batch.is_none(), "nothing launches before the answer");
    assert_eq!(status_of(&domain, ids[0]), HumanStatus::Open);

    // Walking away starts nothing and sends the task nowhere.
    let cancel = BoardIntent::CancelListPicker;
    act(&mut domain, &mut model, &mut host, cancel);
    assert!(host.batch.is_none());
    assert_eq!(domain.get(ids[0]).expect("task").env, None);

    act(&mut domain, &mut model, &mut host, BoardIntent::PrimaryVerb);
    let second = BoardIntent::SelectListOption(1);
    act(&mut domain, &mut model, &mut host, second);
    let (_, jobs) = host.batch.as_ref().expect("launching");
    assert_eq!(jobs.len(), 1);
    assert_eq!(jobs[0].id, ids[0]);
    assert_eq!(jobs[0].env(), Some(&env("vps-1")));
    let key = "tsk-env://gpu-2/mnt/train";
    assert_eq!(
        jobs[0].project(),
        Path::new(key),
        "by its name, not by a place"
    );
    let saved = temp.store.load().expect("load");
    let task = saved.get(ids[0]).expect("task");
    assert_eq!(task.env, Some(env("vps-1")), "saved before the launch");
    assert_eq!(model.message(), Some("dispatching T1 to @builder…"));
}

#[test]
fn an_answer_that_was_not_saved_launches_nothing() {
    let temp = Temp::new("env-ask-unsaved", &["builder"]);
    let (mut domain, mut model, ids) = everywhere(&temp, &["train it"]);
    let mut host = deferred(&temp);
    let mut recovery = SaveRecovery::new();
    select(&mut domain, &mut model, ids[0]);
    let start = BoardIntent::PrimaryVerb;
    act(
        &temp,
        (&mut domain, &mut model),
        &mut recovery,
        &mut host,
        start,
    );
    temp.store.fail_next_save();
    let answer = BoardIntent::ConfirmListPicker;
    act(
        &temp,
        (&mut domain, &mut model),
        &mut recovery,
        &mut host,
        answer,
    );
    assert!(recovery.is_pending());
    assert!(host.batch.is_none());
    let said = model.message().expect("the failure");
    assert!(said.contains("Retry or Cancel"), "{said}");
    let retry = BoardIntent::RetrySave;
    act(
        &temp,
        (&mut domain, &mut model),
        &mut recovery,
        &mut host,
        retry,
    );
    assert_eq!(domain.get(ids[0]).expect("task").env, Some(env("gpu-2")));
    assert_eq!(status_of(&domain, ids[0]), HumanStatus::Open);
}

/// The choice is refused, and another session chose a machine meanwhile: that is no answer to
/// the question on this screen.
#[test]
fn a_refused_answer_launches_nothing_whoever_else_chose_a_machine() {
    let temp = Temp::new("env-ask-refused", &["builder"]);
    let (mut domain, mut model, ids) = everywhere(&temp, &["train it"]);
    let mut host = deferred(&temp);
    let mut recovery = SaveRecovery::new();
    select(&mut domain, &mut model, ids[0]);
    let mut act = |domain: &mut DomainState, model: &mut BoardModel, host: &mut _, intent| {
        act(&temp, (domain, model), &mut recovery, host, intent);
    };
    act(&mut domain, &mut model, &mut host, BoardIntent::PrimaryVerb);
    assert_eq!(options(&model), ["gpu", "vps"]);
    let mut other = temp.store.load().expect("load");
    assert!(other.unregister_environment(&env("vps-1")));
    let sent = other.edit_env(ids[0], Some(env("gpu-2")));
    assert_eq!(sent, Ok(true));
    temp.store.reload_merge_save(&mut other).expect("save");

    // The board takes it up while the picker is open, which still lists what it opened with.
    domain.merge_tasks_from_disk(&temp.store.load().expect("load"));
    model.sync_from_domain(&domain);
    assert_eq!(options(&model), ["gpu", "vps"]);

    let stale = BoardIntent::SelectListOption(1);
    act(&mut domain, &mut model, &mut host, stale);
    assert!(host.batch.is_none(), "launched on the other one's choice");
    assert_eq!(status_of(&domain, ids[0]), HumanStatus::Open);
    let refusal = DomainError::UnknownEnvironment(env("vps-1")).to_string();
    assert_eq!(model.message(), Some(refusal.as_str()));
    let saved = temp.store.load().expect("load");
    assert_eq!(saved.get(ids[0]).expect("task").env, Some(env("gpu-2")));

    // The next start goes where the task says by now.
    act(&mut domain, &mut model, &mut host, BoardIntent::PrimaryVerb);
    let (_, jobs) = host.batch.as_ref().expect("launching");
    assert_eq!(jobs[0].env(), Some(&env("gpu-2")));
}

/// The machine the project's key names is not linked any more. The other one still is.
#[test]
fn a_start_offers_the_machine_that_is_left_when_the_first_one_is_unlinked() {
    let temp = Temp::new("env-ask-left", &["builder"]);
    let (mut domain, mut model, ids) = everywhere(&temp, &["train it"]);
    let mut host = deferred(&temp);
    let mut recovery = SaveRecovery::new();
    let mut act = |domain: &mut DomainState, model: &mut BoardModel, host: &mut _, intent| {
        act(&temp, (domain, model), &mut recovery, host, intent);
    };
    assert!(domain.unregister_environment(&env("gpu-2")));
    temp.store.reload_merge_save(&mut domain).expect("save");
    model.sync_from_domain(&domain);
    select(&mut domain, &mut model, ids[0]);
    act(&mut domain, &mut model, &mut host, BoardIntent::PrimaryVerb);
    assert_eq!(model.list_picker_kind(), Some(ListPickerKind::Env));
    assert_eq!(options(&model), ["vps"]);
    let confirm = BoardIntent::ConfirmListPicker;
    act(&mut domain, &mut model, &mut host, confirm);
    let (_, jobs) = host.batch.as_ref().expect("launching");
    assert_eq!(jobs[0].env(), Some(&env("vps-1")));

    // With none left there is nothing to offer.
    let temp = Temp::new("env-ask-none-left", &["builder"]);
    let (mut domain, mut model, ids) = everywhere(&temp, &["train it"]);
    for id in ["gpu-2", "vps-1"] {
        assert!(domain.unregister_environment(&env(id)));
    }
    temp.store.reload_merge_save(&mut domain).expect("save");
    model.sync_from_domain(&domain);
    select(&mut domain, &mut model, ids[0]);
    let mut host = deferred(&temp);
    let start = BoardIntent::PrimaryVerb;
    let state = (&mut domain, &mut model);
    super::environments::act(&temp, state, &mut SaveRecovery::new(), &mut host, start);
    assert!(!model.list_picker_open() && host.batch.is_none());
    let said = "no machine that has joined this board has this project";
    assert_eq!(model.message(), Some(said));
}

#[test]
fn a_set_launches_only_where_its_card_said() {
    let temp = Temp::new("env-bulk-moved", &["builder"]);
    let (mut domain, mut model, ids) = everywhere(&temp, &["stays", "moves"]);
    let sent = domain.set_env_batch(&ids, Some(env("vps-1")));
    assert_eq!(sent, Ok(true));
    marked(&mut domain, &mut model, &temp, &ids);
    let mut host = deferred(&temp);
    let mut recovery = SaveRecovery::new();
    let mut act = |domain: &mut DomainState, model: &mut BoardModel, host: &mut _, intent| {
        act(&temp, (domain, model), &mut recovery, host, intent);
    };
    act(&mut domain, &mut model, &mut host, BoardIntent::PrimaryVerb);
    let card = frame_text(&model, Rect::new(0, 0, 80, 30));
    assert_eq!(card.matches("runs on vps").count(), 2, "{card}");
    let mut other = temp.store.load().expect("load");
    let moved = other.edit_env(ids[1], Some(env("gpu-2")));
    assert_eq!(moved, Ok(true));
    temp.store.reload_merge_save(&mut other).expect("save");

    let yes = BoardIntent::ConfirmDispatch;
    act(&mut domain, &mut model, &mut host, yes);
    let (_, jobs) = host.batch.as_ref().expect("launching");
    let launching: Vec<_> = jobs
        .iter()
        .map(|job| (job.id, job.env().cloned()))
        .collect();
    assert_eq!(launching, [(ids[0], Some(env("vps-1")))]);
    let run = model.take_bulk_dispatch().expect("run");
    let reason = "moved to gpu since the card opened";
    assert_eq!(run.failed, [("T2".to_string(), reason.to_string())]);
    assert_eq!(status_of(&domain, ids[1]), HumanStatus::Open);
}

/// A machine that runs no agent of the board's, by its own word.
struct NobodyRuns;

impl Handler for NobodyRuns {
    fn request(
        &self,
        _: &Peer,
        method: &str,
        _: serde_json::Value,
    ) -> Result<serde_json::Value, RpcError> {
        assert_eq!(method, "find-agent");
        let absent = FoundAgent {
            pane: "w0:p1".into(),
            label: None,
            agent: PaneAgent::Absent,
        };
        Ok(serde_json::json!(Ok::<_, RootPaneError>(absent)))
    }
}

impl Connector for NobodyRuns {
    fn connect(&self, machine: &EnvId) -> Result<Linked, LinkError> {
        assert_eq!(machine, &env("vps-1"), "where its agent was");
        Ok(linked_to(machine, NobodyRuns))
    }
}

/// A link to `machine`, which answers as `served` does.
fn linked_to(machine: &EnvId, served: impl Handler) -> Linked {
    const WAIT: std::time::Duration = std::time::Duration::from_secs(20);
    {
        let (board_reads, there_writes) = std::io::pipe().expect("pipe");
        let (there_reads, board_writes) = std::io::pipe().expect("pipe");
        let hello = Hello::new(machine.clone(), &METHODS);
        std::thread::spawn(move || {
            let streams = Streams::new(there_reads, there_writes, || {});
            if let Ok(connection) = connect(streams, &hello, None, served, WAIT) {
                connection.wait();
            }
        });
        let streams = Streams::new(board_reads, board_writes, || {});
        let hello = Hello::new(env("board-9"), &[]);
        let connection = connect(streams, &hello, Some(machine), RefuseAll, WAIT);
        Linked {
            name: "vps".into(),
            link: 1,
            connection: connection.expect("connect"),
        }
    }
}

/// A runner whose branch is at another commit than was approved.
struct BaseMoved;

impl Handler for BaseMoved {
    fn request(
        &self,
        _: &Peer,
        method: &str,
        _: serde_json::Value,
    ) -> Result<serde_json::Value, RpcError> {
        match method {
            "launch-ready" => Ok(serde_json::json!("herdr")),
            "launch" => Err(RpcError::new("base-moved", "main moved on")),
            other => Err(RpcError::unknown_method(other)),
        }
    }
}

impl Connector for BaseMoved {
    fn connect(&self, machine: &EnvId) -> Result<Linked, LinkError> {
        Ok(linked_to(machine, BaseMoved))
    }
}

/// The approval is used up by a launch that failed. The board says so at once, and offers to approve
/// another, with no look at the store in between.
#[test]
fn a_launch_that_failed_elsewhere_asks_for_another_approval_at_once() {
    let temp = Temp::new("env-spent", &["builder"]);
    let (mut domain, mut model, ids) = everywhere(&temp, &["train it"]);
    let runner = EnvId::of_device(uuid::Uuid::new_v4());
    temp.store.ensure_board_generation().expect("generation");
    domain.register_environment(&runner, "mini").expect("env");
    domain.set_task_env(ids[0], Some(runner)).expect("env");
    temp.store.reload_merge_save(&mut domain).expect("save");
    let launch = ApprovedAction::Launch {
        base: None,
        base_commit: None,
        brief: Brief::of(domain.get(ids[0]).expect("task")),
    };
    let manifest = domain.manifest_to_keep(ids[0], launch).expect("manifest");
    let signed = SignedManifest {
        manifest: manifest.canonical(),
        signature: "00".repeat(64),
    };
    domain.set_approval(ids[0], Some(signed)).expect("approve");
    temp.store.reload_merge_save(&mut domain).expect("save");
    model.sync_from_domain(&domain);
    select(&mut domain, &mut model, ids[0]);
    let offered = |model: &BoardModel| {
        let mut commands = model.available_commands().into_iter();
        commands.any(|command| command.label == "approve launch")
    };
    assert_eq!(domain.launch_approved(ids[0]), Some(true));
    assert!(!offered(&model));

    let mut host = deferred(&temp);
    host.router = ExecutionRouter::through(BaseMoved, OwnerApprovals::new(&temp.dir, true));
    let mut recovery = SaveRecovery::new();
    let state = (&mut domain, &mut model);
    act(
        &temp,
        state,
        &mut recovery,
        &mut host,
        BoardIntent::PrimaryVerb,
    );
    let (batch, mut jobs) = host.batch.take().expect("launching");
    let job = jobs.pop().expect("the task");
    let failed = crate::dispatch::launch_with_host(&job, None, &mut host);
    assert_eq!(failed.as_ref().expect_err("moved").code(), "base-moved");
    batch.land(job, failed);
    let land = land_bulk_dispatch_with_host;
    land(
        &temp.store,
        &mut domain,
        &mut model,
        &mut recovery,
        &mut |_| {},
    )
    .expect("land");
    assert_eq!(domain.launch_approved(ids[0]), Some(false));
    assert!(offered(&model));
    let message = model.message().expect("it says why");
    assert!(message.contains("main moved on"), "{message}");
}

/// The task names no machine: only its dispatch says where the agent was, and the relaunch goes
/// there again.
#[test]
fn a_start_whose_agent_is_gone_on_another_machine_asks_with_its_name() {
    let temp = Temp::new("env-relaunch", &["builder"]);
    let (mut domain, mut model, ids) = everywhere(&temp, &["train it"]);
    let run = Dispatch {
        env: Some(env("vps-1")),
        operation_id: Some(uuid::Uuid::new_v4()),
        ..super::bulk_dispatch::earlier_dispatch()
    };
    domain.record_dispatch(ids[0], run).expect("dispatch");
    temp.store.reload_merge_save(&mut domain).expect("save");
    domain
        .set_status(ids[0], HumanStatus::Ready)
        .expect("ready");
    temp.store.reload_merge_save(&mut domain).expect("save");
    assert_eq!(domain.get(ids[0]).expect("task").env, None);
    model.sync_from_domain(&domain);
    select(&mut domain, &mut model, ids[0]);
    let mut host = deferred(&temp);
    host.router = ExecutionRouter::through(NobodyRuns, OwnerApprovals::new(&temp.dir, true));
    let mut recovery = SaveRecovery::new();
    let mut act = |domain: &mut DomainState, model: &mut BoardModel, host: &mut _, intent| {
        act(&temp, (domain, model), &mut recovery, host, intent);
    };
    act(&mut domain, &mut model, &mut host, BoardIntent::PrimaryVerb);
    assert!(host.batch.is_none(), "asked first");
    for width in [40, 80, 120] {
        let card = frame_text(&model, Rect::new(0, 0, width, 30));
        assert!(card.contains("runs on"), "{width}:\n{card}");
        assert!(card.contains("vps"), "{width}:\n{card}");
        assert!(!card.contains("gpu"), "{width}:\n{card}");
    }
    let yes = BoardIntent::ConfirmDispatch;
    act(&mut domain, &mut model, &mut host, yes);
    let (_, jobs) = host.batch.as_ref().expect("launching");
    assert_eq!(jobs[0].env(), Some(&env("vps-1")));
}

/// Cleaned up and sent elsewhere while the card was open: `y` was said to another machine.
#[test]
fn a_relaunch_goes_only_where_its_card_said() {
    let temp = Temp::new("env-relaunch-moved", &["builder"]);
    let (mut domain, mut model, ids) = everywhere(&temp, &["train it"]);
    let run = Dispatch {
        env: Some(env("vps-1")),
        ..super::bulk_dispatch::earlier_dispatch()
    };
    domain.record_dispatch(ids[0], run).expect("dispatch");
    temp.store.reload_merge_save(&mut domain).expect("save");
    let builder = "builder".to_string();
    crate::app::dispatch_flow::start::open_relaunch_card(
        &domain, &mut model, ids[0], builder, true,
    );
    let mut other = temp.store.load().expect("load");
    let cleaned = other.record_dispatch_cleaned(ids[0], CleanupOutcome::Removed);
    cleaned.expect("cleaned");
    temp.store.reload_merge_save(&mut other).expect("save");
    let moved = other.edit_env(ids[0], Some(env("gpu-2")));
    assert_eq!(moved, Ok(true));
    temp.store.reload_merge_save(&mut other).expect("save");
    let mut host = deferred(&temp);
    let mut recovery = SaveRecovery::new();
    let yes = BoardIntent::ConfirmDispatch;
    let state = (&mut domain, &mut model);
    act(&temp, state, &mut recovery, &mut host, yes);
    assert!(host.batch.is_none());
    let said = "that task changed elsewhere · nothing started";
    assert_eq!(model.message(), Some(said));
}

#[test]
fn dispatch_again_asks_too_once_the_old_worktree_is_gone() {
    let temp = Temp::new("env-again", &["builder"]);
    let (mut domain, mut model, ids) = everywhere(&temp, &["train it"]);
    let run = Dispatch {
        env: Some(env("gpu-2")),
        ..super::bulk_dispatch::earlier_dispatch()
    };
    domain.record_dispatch(ids[0], run).expect("dispatch");
    temp.store.reload_merge_save(&mut domain).expect("save");
    let cleaned = CleanupOutcome::Removed;
    let cleaned = domain.record_dispatch_cleaned(ids[0], cleaned);
    cleaned.expect("cleaned");
    temp.store.reload_merge_save(&mut domain).expect("save");
    model.sync_from_domain(&domain);
    select(&mut domain, &mut model, ids[0]);
    let mut host = deferred(&temp);
    let mut recovery = SaveRecovery::new();
    for intent in [BoardIntent::DispatchAgain, BoardIntent::ConfirmListPicker] {
        assert!(host.batch.is_none());
        act(
            &temp,
            (&mut domain, &mut model),
            &mut recovery,
            &mut host,
            intent,
        );
    }
    let (_, jobs) = host.batch.as_ref().expect("launching");
    assert_eq!(jobs[0].env(), Some(&env("gpu-2")));
}

#[test]
fn a_marked_set_leaves_out_what_could_go_to_two_machines_and_names_the_rest() {
    let temp = Temp::new("env-bulk", &["builder"]);
    let (mut domain, mut model, ids) = everywhere(&temp, &["on vps", "anywhere"]);
    let sent = domain.edit_env(ids[0], Some(env("vps-1")));
    assert_eq!(sent, Ok(true));
    marked(&mut domain, &mut model, &temp, &ids);
    let mut host = deferred(&temp);
    let mut recovery = SaveRecovery::new();
    let start = BoardIntent::PrimaryVerb;
    act(
        &temp,
        (&mut domain, &mut model),
        &mut recovery,
        &mut host,
        start,
    );
    let prompt = model.dispatch_prompt().expect("card");
    let launch: Vec<_> = prompt.launch.iter().map(|job| job.id).collect();
    assert_eq!(launch, [ids[0]]);
    let reason = "on several machines (e chooses one)";
    assert_eq!(prompt.skipped, [("T2".to_string(), reason.to_string())]);
    for width in [40, 80, 120] {
        let card = frame_text(&model, Rect::new(0, 0, width, 30));
        assert!(card.contains("@builder  runs on vps"), "{width}:\n{card}");
    }
}

/// With one machine a card has no word about it. The other fixtures pin the rest of it.
#[test]
fn a_card_of_a_board_with_one_machine_names_none() {
    let temp = Temp::new("env-none", &["builder"]);
    let (mut domain, mut model, ids) = board(&temp, &["one", "two"]);
    for id in &ids {
        domain.assign(*id, Some("builder".into())).expect("assign");
    }
    marked(&mut domain, &mut model, &temp, &ids);
    let mut host = fake_host(&temp);
    handle(
        &temp,
        &mut domain,
        &mut model,
        BoardIntent::PrimaryVerb,
        &mut host,
    );
    let card = frame_text(&model, Rect::new(0, 0, 80, 30));
    assert!(card.contains("T1  @builder  from default"), "{card}");
    assert!(!card.contains("runs on"), "{card}");
}
