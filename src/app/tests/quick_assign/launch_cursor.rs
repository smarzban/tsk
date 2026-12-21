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
