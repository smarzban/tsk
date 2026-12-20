use crate::domain::DomainState;
use crate::domain::ProvenanceOrigin;
use crate::ui::board::apply_intent;
use crate::ui::input::BoardIntent;
use crate::ui::queue::NavTab;
use std::path::PathBuf;

/// The projects index's View selector replaces the index with one thread's flat
/// cross-project task board.
#[test]
fn projects_view_thread_renders_cross_project_matches() {
    use crate::ui::queue::SectionKind;

    let mut domain = DomainState::new();
    for (title, path) in [
        ("alpha release task", "/repos/alpha"),
        ("beta release task", "/repos/beta"),
    ] {
        domain
            .create(
                title,
                None,
                crate::domain::TaskScope::Project { path: path.into() },
                ProvenanceOrigin::Manual,
                Some("release".into()),
            )
            .expect("create threaded task");
    }
    let mut model =
        crate::ui::board::BoardModel::from_domain(&domain, Some(PathBuf::from("/repos/alpha")));
    apply_intent(
        &mut domain,
        &mut model,
        BoardIntent::SelectNavTab(NavTab::Projects),
        None,
    )
    .expect("projects index");
    apply_intent(
        &mut domain,
        &mut model,
        BoardIntent::OpenProjectsViewPicker,
        None,
    )
    .expect("open view picker");
    assert!(model.list_picker_open(), "the View picker opens");
    // The picker's first row is Overview; move once to the first thread, then confirm.
    apply_intent(&mut domain, &mut model, BoardIntent::ListPickerNext, None)
        .expect("move to first thread");
    apply_intent(
        &mut domain,
        &mut model,
        BoardIntent::ConfirmListPicker,
        None,
    )
    .expect("apply thread view");

    let view = model.queue_view();
    assert!(
        view.projects.is_empty(),
        "the thread view replaces the project index rows"
    );
    let listed: Vec<_> = view
        .sections
        .iter()
        .flat_map(|section| section.task_ids.iter().copied())
        .collect();
    assert_eq!(listed.len(), 2, "both projects' release tasks list flat");
    assert!(
        view.sections
            .iter()
            .all(|section| section.project_label.is_none()),
        "no thread/project nesting"
    );
    let _ = SectionKind::NeedsYou;
}
