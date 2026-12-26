use std::time::SystemTime;

use super::*;
use crate::domain::{
    AgentHost, Artifact, BlockDraft, Dispatch, HumanStatus, ProvenanceOrigin, TaskEvent,
};

fn env(id: &str) -> EnvId {
    EnvId::parse(id).expect("env id")
}

fn project(path: &str) -> TaskScope {
    TaskScope::Project { path: path.into() }
}

fn add(state: &mut DomainState, title: &str, scope: TaskScope) -> Uuid {
    let id = state
        .create(title, None, scope, ProvenanceOrigin::Manual, None)
        .expect("create");
    state.assign_numbers_for_persistence();
    id
}

/// A board that knows `linux` and holds `count` tasks of its own.
fn board(count: usize) -> DomainState {
    let mut state = DomainState::new();
    state
        .register_environment(&env("linux"), "devbox")
        .expect("env");
    for n in 0..count {
        add(&mut state, &format!("own {n}"), TaskScope::Global);
    }
    state
}

fn dispatch(cleaned: bool) -> Dispatch {
    Dispatch {
        argv: vec!["claude".into()],
        worktree: "/srv/w/t1".into(),
        branch: "tsk/t1".into(),
        base: None,
        base_ref: None,
        base_commit: None,
        base_remote: None,
        host: AgentHost::Herdr,
        session: "w1".into(),
        at: SystemTime::now(),
        cleaned,
        env: None,
        operation_id: None,
    }
}

fn import(board: &mut DomainState, source: &DomainState) -> Vec<(u64, u64)> {
    board
        .import_tasks(
            &env("linux"),
            Some(&env("board")),
            source.clone(),
            &BTreeSet::new(),
        )
        .expect("import")
        .into_iter()
        .map(|task| (task.from, task.number))
        .collect()
}

#[test]
fn numbers_continue_here_and_every_reference_follows_its_task() {
    let mut there = DomainState::new();
    let ids: Vec<Uuid> = (1..=5)
        .map(|n| add(&mut there, &format!("there {n}"), TaskScope::Global))
        .collect();
    // T1 -> T3 -> {T5, T2}, and T4 waits on T2 through a block. T2 is deleted without the links
    // to it being dropped, as an older store may hold.
    there.set_after(ids[0], &[3]).expect("after");
    there.set_after(ids[2], &[5]).expect("after");
    there.task_mut(ids[2]).expect("task").after.push(2);
    there
        .block(
            ids[3],
            BlockDraft {
                on: BlockOn::Task(2),
                ..BlockDraft::default()
            },
            "you",
        )
        .expect("block");
    there.set_on(ids[3], BlockOn::Task(1)).expect("on");
    there.task_mut(ids[1]).expect("task").soft_deleted = true;
    let started = TaskEvent {
        detail: Some(EventDetail {
            after: Some(5),
            ..EventDetail::default()
        }),
        ..TaskEvent::new(TaskEventKind::StatusSet, SystemTime::now())
    };
    there.task_mut(ids[2]).expect("task").history.push(started);

    let mut here = board(7);
    let revision = there.get(ids[0]).expect("task").revision;
    assert_eq!(
        import(&mut here, &there),
        [(1, 8), (3, 9), (4, 10), (5, 11)]
    );
    let task = |id: Uuid| here.get(id).expect("imported");
    assert_eq!(task(ids[0]).after, [9]);
    assert_eq!(task(ids[2]).after, [11], "the deleted T2 waits on nothing");
    assert_ne!(task(ids[0]).revision, revision);
    assert_eq!(here.next_task_number, 12);
    assert_eq!(here.undo_len(), 0);

    assert_eq!(
        task(ids[3]).block.as_ref().expect("block").on,
        BlockOn::Task(8)
    );
    let detail = |id: Uuid| task(id).history.last().unwrap().detail.clone().unwrap();
    let moved = detail(ids[3]);
    assert_eq!(moved.on_from, Some(BlockOn::Other("T2 on devbox".into())));
    assert_eq!(moved.on_to, Some(BlockOn::Task(8)));
    assert_eq!(detail(ids[2]).after, Some(11));
}

#[test]
fn a_repeat_adds_only_new_tasks_and_links_them_to_the_ones_already_here() {
    let mut there = DomainState::new();
    let first = add(&mut there, "first", TaskScope::Global);
    let deleted_here = add(&mut there, "second", TaskScope::Global);
    let mut here = board(1);
    assert_eq!(import(&mut here, &there), [(1, 2), (2, 3)]);
    assert_eq!(import(&mut here, &there), []);

    // Edited here, deleted here for good, and a new one there that runs after both.
    here.edit(first, "renamed", None, TaskScope::Global, None)
        .expect("edit");
    here.remove_tasks(&BTreeSet::from([deleted_here]));
    let third = add(&mut there, "third", TaskScope::Global);
    there.set_after(third, &[1, 2]).expect("after");
    let added = here
        .import_tasks(&env("linux"), None, there, &BTreeSet::from([deleted_here]))
        .expect("import");
    assert_eq!(added.len(), 1);
    assert_eq!(here.get(first).expect("first").title, "renamed");
    assert!(here.get(deleted_here).is_none(), "it stays deleted");
    assert_eq!(here.get(third).expect("third").after, [2]);
}

#[test]
fn projects_map_to_their_checkout_here_or_stay_on_that_machine() {
    let linux = env("linux");
    let mut there = DomainState::new();
    let shared = add(&mut there, "shared", project("/srv/api"));
    let only = add(&mut there, "only there", project("/srv/tools/"));
    let desk = add(&mut there, "desk", TaskScope::Global);
    let back = add(&mut there, "back", project("tsk-env://board/work/site"));
    there
        .set_project_title("/srv/tools/", "Tools")
        .expect("title");
    there.archive_project("/srv/tools/").expect("archive");
    there
        .set_project_title("/srv/api", "Theirs")
        .expect("title");

    let mut here = board(0);
    here.register_checkout("/work/api", &linux, "/srv/api/")
        .expect("checkout");
    import(&mut here, &there);
    let task = |id: Uuid| here.get(id).expect("imported");
    assert_eq!(task(shared).scope, project("/work/api"));
    assert_eq!(here.project_title("/work/api"), None, "ours keeps its name");
    assert_eq!(task(shared).env, Some(linux.clone()));
    let key = "tsk-env://linux/srv/tools";
    assert_eq!(task(only).scope, project(key));
    assert_eq!(here.project_title(key), Some("Tools"));
    assert!(here.is_project_archived(key));
    assert_eq!(here.projects()[key].default_env, Some(linux));
    assert_eq!(task(desk).env, None);
    // What that store calls our machine is a plain local project here.
    assert_eq!(task(back).scope, project("/work/site"));
    assert_eq!(here.env_of(task(back)), None);

    let mut legacy = DomainState::new();
    add(&mut legacy, "legacy", project("atlas"));
    let before = here.tasks().len();
    assert_eq!(
        here.import_tasks(&env("linux"), None, legacy, &BTreeSet::new()),
        Err(DomainError::UnmappedProject("atlas".into()))
    );
    assert_eq!(here.tasks().len(), before);
}

/// The imported store may know a third machine, and so may this board.
#[test]
fn a_project_on_a_third_machine_joins_the_one_checked_out_there() {
    let third = env("server");
    let mut there = DomainState::new();
    let shared = add(&mut there, "shared", project("tsk-env://server/srv/api"));
    let only = add(&mut there, "only", project("tsk-env://server/srv/tools"));

    let mut here = board(0);
    here.register_environment(&third, "server").expect("env");
    here.register_checkout("/work/api", &third, "/srv/api")
        .expect("checkout");
    import(&mut here, &there);
    let task = |id: Uuid| here.get(id).expect("imported");
    assert_eq!(task(shared).scope, project("/work/api"));
    assert_eq!(task(shared).env, Some(third.clone()), "it still runs there");
    assert_eq!(task(only).scope, project("tsk-env://server/srv/tools"));
    assert_eq!(here.env_of(task(only)), Some(third));
}

#[test]
fn a_taken_title_stays_behind() {
    let mut there = DomainState::new();
    add(&mut there, "there", project("/srv/tools"));
    there
        .set_project_title("/srv/tools", "Tools")
        .expect("title");
    let mut here = board(0);
    add(&mut here, "here", project("/work/tools"));
    here.set_project_title("/work/tools", "tools")
        .expect("title");
    import(&mut here, &there);
    assert_eq!(here.project_title("tsk-env://linux/srv/tools"), None);
}

/// "No environment" there is that machine, never this one.
#[test]
fn records_of_files_and_runs_name_the_machine_they_are_on() {
    let mut there = DomainState::new();
    let id = add(&mut there, "ran", project("/srv/api"));
    there.record_dispatch(id, dispatch(true)).expect("dispatch");
    // A file of the machine it is added on, so a path by that one's rules.
    let shot = if cfg!(windows) {
        r"C:\srv\shot.png"
    } else {
        "/srv/shot.png"
    };
    there.add_artifact(id, shot, None, 0, "you").expect("file");
    there
        .add_artifact(id, "https://example.com/pr/1", None, 0, "you")
        .expect("url");
    let mut here = board(0);
    import(&mut here, &there);
    let task = here.get(id).expect("imported");
    let linux = Some(env("linux"));
    assert_eq!(task.dispatch.as_ref().expect("dispatch").env, linux);
    let on = |artifact: &Artifact| artifact.env.clone();
    assert_eq!(
        task.artifacts.iter().map(on).collect::<Vec<_>>(),
        [linux.clone(), None]
    );
    let noted: Vec<Option<EnvId>> = task
        .history
        .iter()
        .filter_map(|event| Some(event.detail.as_ref()?.env.clone()))
        .collect();
    assert_eq!(noted, [linux.clone(), linux, None]);
}

#[test]
fn notices_and_deleted_tasks_stay_behind() {
    let mut there = DomainState::new();
    there
        .create_notice(
            "a",
            "notice",
            None,
            HumanStatus::Open,
            TaskScope::Global,
            vec![],
        )
        .expect("notice");
    let deleted = add(&mut there, "deleted", TaskScope::Global);
    there.soft_delete(deleted).expect("delete");
    let mut here = board(0);
    assert_eq!(import(&mut here, &there), []);
    assert!(here.tasks().is_empty());
}

/// A task keeps its id, so a prerequisite named by one is still the same. One that was deleted
/// there would be unknown here, and an unknown one is waited on.
#[test]
fn a_prerequisite_named_by_id_comes_along_unless_it_was_deleted_there() {
    let mut there = DomainState::new();
    let gone = add(&mut there, "gone", TaskScope::Global);
    let waiting = add(&mut there, "waiting", TaskScope::Global);
    let elsewhere = Uuid::new_v4();
    there.task_mut(waiting).expect("task").after_ids = vec![gone, elsewhere];
    there.task_mut(gone).expect("task").soft_deleted = true;
    let mut here = board(1);
    assert_eq!(import(&mut here, &there), [(2, 2)]);
    let task = here.get(waiting).expect("imported");
    assert_eq!(task.after_ids, [elsewhere]);
}
