//! Board dispatch cursor targeting tests relocated from `dispatch/tests/launch.rs`.

use std::path::PathBuf;

use crate::dispatch::{DispatchError, HostKind};
use crate::domain::{ProvenanceOrigin, TaskScope};
use crate::ui::board::{apply_intent, BoardModel};
use crate::ui::input::BoardIntent;

use super::{fake_host, Temp, PROJECT};

#[test]
fn board_dispatch_uses_only_the_cursor_and_clears_a_marked_set() {
    let temp = Temp::new("cursor-clears-mark", &["implementer"]);
    let profiles = temp.profiles();
    let (mut state, _, ids) = super::board(&temp, &["first"]);
    let first = ids[0];
    state
        .assign(first, Some("implementer".into()))
        .expect("assign");
    let second = state
        .create_assigned(
            "second",
            None,
            TaskScope::Project {
                path: PROJECT.into(),
            },
            ProvenanceOrigin::Manual,
            None,
            Some("implementer".into()),
        )
        .expect("second");
    state.assign_numbers_for_persistence();
    let mut model = BoardModel::from_domain(&state, Some(PathBuf::from(PROJECT)));
    model.set_selected_project(Some(PathBuf::from(PROJECT)));
    model.set_agent_profiles(&profiles);
    let second_index = model
        .visible_ids()
        .iter()
        .position(|id| *id == second)
        .expect("second visible");
    apply_intent(&mut state, &mut model, BoardIntent::ToggleMarkMode, None).expect("mark mode");
    apply_intent(
        &mut state,
        &mut model,
        BoardIntent::SelectIndex(second_index),
        None,
    )
    .expect("select second");
    apply_intent(&mut state, &mut model, BoardIntent::MarkToggle, None).expect("mark second");
    let first_index = model
        .visible_ids()
        .iter()
        .position(|id| *id == first)
        .expect("first visible");
    apply_intent(
        &mut state,
        &mut model,
        BoardIntent::SelectIndex(first_index),
        None,
    )
    .expect("select first");
    temp.store
        .reload_merge_save(&mut state)
        .expect("save the board");

    let mut host = fake_host(&temp);
    crate::app::dispatch_task_with_host(
        &mut state,
        &mut model,
        first,
        &profiles,
        false,
        HostKind::Herdr,
        &mut host,
    )
    .expect("dispatch cursor");

    assert!(state.get(first).expect("first").dispatch.is_some());
    assert!(state.get(second).expect("second").dispatch.is_none());
    assert!(model.marked_ids().is_empty());
    assert!(!model.mark_mode_active());
}

#[test]
fn board_dispatch_never_retargets_after_a_refresh_moves_the_cursor() {
    let temp = Temp::new("cursor-no-retarget", &["implementer"]);
    let profiles = temp.profiles();
    let (mut state, _, ids) = super::board(&temp, &["first"]);
    let first = ids[0];
    state
        .assign(first, Some("implementer".into()))
        .expect("assign");
    let second = state
        .create_assigned(
            "second",
            None,
            TaskScope::Project {
                path: PROJECT.into(),
            },
            ProvenanceOrigin::Manual,
            None,
            Some("implementer".into()),
        )
        .expect("second");
    state.assign_numbers_for_persistence();
    let mut model = BoardModel::from_domain(&state, Some(PathBuf::from(PROJECT)));
    model.set_selected_project(Some(PathBuf::from(PROJECT)));
    model.set_agent_profiles(&profiles);
    assert_eq!(model.selected_id(), Some(first));
    state.soft_delete(first).expect("concurrent deletion");
    model.sync_from_domain(&state);
    assert_eq!(
        model.selected_id(),
        Some(second),
        "refresh moved the cursor"
    );
    let mut host = fake_host(&temp);

    assert_eq!(
        crate::app::dispatch_task_with_host(
            &mut state,
            &mut model,
            first,
            &profiles,
            false,
            HostKind::Herdr,
            &mut host,
        ),
        Err(DispatchError::SoftDeletedTask)
    );
    assert!(state.get(second).expect("second").dispatch.is_none());
    assert_eq!(host.launched, 0);
}

#[test]
fn board_and_bulk_dispatch_report_person_assignees_without_calling_them_unassigned() {
    use crate::domain::{Assignee, OWNER};

    let temp = Temp::new("person-refusal", &["builder"]);
    let profiles = temp.profiles();
    let (mut state, mut model, ids) = super::board(&temp, &["you task", "dana task", "same name"]);
    let mut recovery = crate::save_recovery::SaveRecovery::default();
    let mut host = fake_host(&temp);

    state
        .assign(ids[0], Some(Assignee::person(OWNER)))
        .expect("you");
    state
        .assign(ids[1], Some(Assignee::person("dana")))
        .expect("dana");
    state
        .assign(ids[2], Some(Assignee::person("builder")))
        .expect("person matching profile");
    temp.store.save(&state).expect("save");
    model.sync_from_domain(&state);

    for (id, expected) in [
        (ids[0], "assigned to you, not an agent profile"),
        (ids[1], "@dana is a person, not an agent profile"),
        (
            ids[2],
            "@builder is assigned as a person: press @ to pick the agent profile",
        ),
    ] {
        crate::app::dispatch_flow::run_board_dispatch(
            &temp.store,
            &mut state,
            &mut model,
            &mut recovery,
            Some(id),
            false,
            HostKind::Herdr,
            &mut host,
            &mut |_| {},
        );
        assert_eq!(model.message(), Some(expected));
    }

    let (launch, skipped) =
        super::check_marked_dispatches(&state, ids.clone(), &profiles, HostKind::Herdr);
    assert!(launch.is_empty());
    assert_eq!(
        skipped,
        vec![
            ("T1".into(), "assigned to you".into()),
            ("T2".into(), "assigned to @dana (person)".into()),
            ("T3".into(), "assigned to @builder (person)".into()),
        ]
    );
    assert_eq!(host.launched, 0);
}
