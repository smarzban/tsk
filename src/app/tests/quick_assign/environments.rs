//! Starting tasks of a project that is on other machines.

use super::bulk_dispatch::{deferred, marked};
use super::*;
use crate::domain::{CleanupOutcome, Dispatch, EnvId};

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
    let checkout = domain.register_checkout(&path, &vps, "/srv/train");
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
    assert_eq!(jobs[0].project(), Path::new("/srv/train"));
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
