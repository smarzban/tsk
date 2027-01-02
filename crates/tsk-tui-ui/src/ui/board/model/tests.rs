use std::collections::BTreeSet;
use std::path::{Path, PathBuf};
use std::time::Instant;

use uuid::Uuid;

use crate::domain::{DomainState, HumanStatus, TaskScope};
use crate::ui::capture::CaptureField;
use crate::ui::input::BoardIntent;
use crate::ui::mouse::BoardPopup;
use crate::ui::queue::{
    self, AssigneeFilter, EnvFilter, GroupBy, NavTab, ProjectFilter, ProjectSort, SectionKind,
    SortBy, ThreadFilter,
};
use crate::ui::tier::WideStage;

use super::runs::QUIT_CLEANUP_BOUND;
use super::*;
#[test]
fn a_quit_waiting_on_cleanup_also_waits_for_a_launch_past_its_bound() {
    let mut model = super::BoardModel::from_domain(&crate::domain::DomainState::new(), None);
    model.begin_quit_after_cleanup();
    assert!(model.quit_after_cleanup_due(), "nothing runs: quit");
    model.begin_bulk_dispatch(super::BulkDispatchRun::new(
        crate::dispatch::LaunchBatch::new(1),
        1,
    ));
    model.quit_after_cleanup = Some(std::time::Instant::now() - std::time::Duration::from_secs(1));
    assert!(
        !model.quit_after_cleanup_due(),
        "the bound never cuts a launch short"
    );
    model.take_bulk_dispatch();
    assert!(model.quit_after_cleanup_due());
    model.begin_replies(super::ReplyRun {
        batch: crate::dispatch::ReplyBatch::new(1),
        closing: false,
        landed: Vec::new(),
    });
    assert!(!model.quit_after_cleanup_due(), "nor a reply on its way");
}

use crate::domain::ProvenanceOrigin;

fn run_row(number: u64, state: CleanupRowState) -> CleanupRunRow {
    CleanupRunRow {
        task_id: Uuid::new_v4(),
        number,
        slot: Some(0),
        inspected: None,
        state,
    }
}

fn cleaned() -> CleanupRowState {
    CleanupRowState::cleaned(None)
}

fn kept(short: &str) -> CleanupRowState {
    CleanupRowState::Kept {
        short: short.into(),
        full: short.into(),
    }
}

fn run(rows: Vec<CleanupRunRow>, bulk: Option<(usize, usize)>) -> CleanupRun {
    CleanupRun {
        job: crate::dispatch::CleanupJob::new(0),
        rows,
        bulk,
        refused: Vec::new(),
        settled: true,
        waiting: Vec::new(),
        plan: Vec::new(),
        start_deadline: Instant::now(),
        started: true,
        merged: Vec::new(),
        unmerged: Vec::new(),
        workspaces: Vec::new(),
        closing: None,
    }
}

/// A 60-task board over two projects and the desk, every status represented.
fn view_cache_domain() -> DomainState {
    let mut domain = DomainState::new();
    for i in 0..60u64 {
        let scope = if i % 7 == 0 {
            TaskScope::Global
        } else {
            TaskScope::Project {
                path: format!("/repos/cache-{}", i % 2),
            }
        };
        let id = domain
            .create(
                format!("cache task {i}"),
                None,
                scope,
                ProvenanceOrigin::Manual,
                None,
            )
            .expect("create");
        let status = [
            HumanStatus::Ready,
            HumanStatus::Started,
            HumanStatus::Review,
            HumanStatus::Done,
        ][(i % 4) as usize];
        if status != HumanStatus::Ready {
            domain.set_status(id, status).expect("status");
        }
    }
    domain
}

fn paint(model: &BoardModel) {
    let mut terminal =
        ratatui_core::terminal::Terminal::new(ratatui_core::backend::TestBackend::new(80, 24))
            .expect("terminal");
    terminal
        .draw(|frame| {
            let _ = super::super::draw_board(frame, model);
        })
        .expect("draw");
}

/// Opening the board builds one queue view per distinct destination it passes through,
/// and painting the first frame reuses it instead of building it again.
#[test]
fn cold_start_builds_the_queue_view_once_and_the_first_frame_reuses_it() {
    let domain = view_cache_domain();
    let model = BoardModel::from_domain(&domain, Some(PathBuf::from("/repos/cache-1")));
    let opened = model.queue_view_builds();
    // The desk the session starts on, then the project the invocation opens.
    assert_eq!(opened, 2, "one build per destination, not one per caller");
    paint(&model);
    paint(&model);
    assert_eq!(
        model.queue_view_builds(),
        opened,
        "painting reuses the view"
    );
}

/// Selection moves change no queue input, so a run of them, each followed by a paint,
/// builds no view at all.
#[test]
fn navigation_builds_no_queue_view() {
    let mut domain = view_cache_domain();
    let mut model = BoardModel::from_domain(&domain, Some(PathBuf::from("/repos/cache-1")));
    paint(&model);
    let before = model.queue_view_builds();
    let first = model.selection_id;
    for _ in 0..25 {
        super::super::apply_intent(&mut domain, &mut model, BoardIntent::SelectNext, None)
            .expect("next");
        paint(&model);
    }
    assert_ne!(model.selection_id, first, "the selection moved");
    for _ in 0..5 {
        super::super::apply_intent(&mut domain, &mut model, BoardIntent::SelectPrev, None)
            .expect("prev");
        paint(&model);
    }
    assert_eq!(model.queue_view_builds(), before);
}

/// A sync is a new snapshot: the next lookup builds a view that shows the change, and the
/// one after reuses it.
#[test]
fn sync_from_domain_rebuilds_the_view_once_and_shows_the_change() {
    let mut domain = view_cache_domain();
    let mut model = BoardModel::from_domain(&domain, Some(PathBuf::from("/repos/cache-1")));
    let _ = model.queue_view();
    let before = model.queue_view_builds();
    let id = domain
        .create(
            "arrived from disk",
            None,
            TaskScope::Project {
                path: "/repos/cache-1".into(),
            },
            ProvenanceOrigin::Manual,
            None,
        )
        .expect("create");
    model.sync_from_domain(&domain);
    assert!(model.visible_ids().contains(&id), "the new task is listed");
    let after_sync = model.queue_view_builds();
    assert!(after_sync > before, "a new snapshot builds a new view");
    let _ = model.queue_view();
    let _ = model.visible_ids();
    paint(&model);
    assert_eq!(model.queue_view_builds(), after_sync);
}

/// Every session input the view reads invalidates it: changing one gives the view a
/// fresh build that matches what an uncached board would show.
#[test]
fn each_view_input_change_rebuilds_the_view() {
    let domain = view_cache_domain();
    let mut model = BoardModel::from_domain(&domain, Some(PathBuf::from("/repos/cache-1")));
    let check = |model: &BoardModel, what: &str, before: u64| {
        let view = model.queue_view();
        assert_eq!(
            model.queue_view_builds(),
            before + 1,
            "{what} rebuilt the view"
        );
        assert_eq!(*view, model.build_queue_view(), "{what} view is fresh");
        model.queue_view_builds()
    };
    let mut builds = {
        let _ = model.queue_view();
        model.queue_view_builds()
    };
    model.drawer_open = !model.drawer_open;
    builds = check(&model, "drawer", builds);
    model.search_query = "task 1".into();
    builds = check(&model, "search", builds);
    model.project_layout.group = GroupBy::Thread;
    builds = check(&model, "group", builds);
    model.project_layout.sort = SortBy::Thread;
    builds = check(&model, "sort", builds);
    model.filter = BoardFilter::thread(ThreadFilter::Named("x".into()));
    builds = check(&model, "filter", builds);
    model.board_location = BoardLocation::Desk;
    builds = check(&model, "location", builds);
    model.desk_filter.project = ProjectFilter::Desk;
    builds = check(&model, "desk filter", builds);
    model.board_location = BoardLocation::Projects;
    builds = check(&model, "projects", builds);
    model.project_sort = ProjectSort::Newest;
    let _ = check(&model, "project sort", builds);
}

/// Closing the popup closes the launch card with it: a card left behind would still
/// paint and take the arrows while the board reads as `Normal`.
#[test]
fn closing_the_popup_closes_the_launch_card() {
    let mut model = BoardModel::from_domain(&DomainState::new(), None);
    model.ui.modal = Some(ActiveModal::LaunchCard(
        super::super::launch_card::LaunchPrompt::new(PathBuf::from("/repos/archived"), None),
    ));
    assert_eq!(model.input_mode(), BoardInputMode::LaunchCard);
    model.close_popup();
    assert_eq!(model.input_mode(), BoardInputMode::Normal);
    assert!(
        model.launch_card().is_none(),
        "the card closed with the popup"
    );
}

/// A task-page save lands only when every field it staged is in the domain, its `after`
/// list included: until then the form and its mode stay, so a lost list is retryable.
#[test]
fn a_task_edit_save_lands_only_once_its_after_list_has() {
    let mut domain = DomainState::new();
    let create = |domain: &mut DomainState, title: &str| {
        domain
            .create(
                title,
                None,
                TaskScope::Global,
                ProvenanceOrigin::Manual,
                None,
            )
            .expect("create")
    };
    let first = create(&mut domain, "first");
    let id = create(&mut domain, "second");
    domain.assign_numbers_for_persistence();
    let mut model = BoardModel::from_domain(&domain, None);
    let task = domain.get(id).expect("task").clone();
    let after = vec![domain
        .get(first)
        .and_then(|task| task.number)
        .expect("number")];
    model.task_edit_save = Some(TaskEditSave {
        id,
        edit: crate::domain::TaskEdit {
            title: Some(task.title.clone()),
            after: Some(after.clone()),
            ..Default::default()
        },
        selected_step: None,
    });
    model.sync_from_domain(&domain);
    assert!(
        model.task_edit_save.is_some(),
        "every other field matches, but the after list has not landed"
    );
    domain.set_after(id, &after).expect("after");
    model.sync_from_domain(&domain);
    assert!(model.task_edit_save.is_none(), "now it has landed");
}

#[test]
fn cleanup_summaries_count_and_name_only_what_was_kept() {
    let all = run(
        (160..165)
            .map(|number| run_row(number, cleaned()))
            .collect(),
        Some((5, 0)),
    );
    assert_eq!(all.summary(), ("done 5 · cleaned 5".to_string(), true));

    let mut rows: Vec<_> = (160..164)
        .map(|number| run_row(number, cleaned()))
        .collect();
    rows.push(run_row(164, kept("uncommitted changes")));
    assert_eq!(
        run(rows, Some((5, 0))).summary(),
        (
            "done 5 · cleaned 4 · kept T164 (uncommitted changes)".to_string(),
            false
        )
    );
    let branch = run(
        vec![
            run_row(156, cleaned()),
            run_row(
                157,
                CleanupRowState::cleaned(Some((
                    "not merged".into(),
                    "not merged into main".into(),
                ))),
            ),
        ],
        Some((2, 0)),
    );
    assert_eq!(
        branch.summary(),
        (
            "done 2 · cleaned 2 · branch kept T157 (not merged)".to_string(),
            false
        )
    );

    // Past the width, counts only: never wider than the status row.
    let many = run(
        (1..=4)
            .map(|number| run_row(number, kept("uncommitted changes")))
            .chain([run_row(5, cleaned())])
            .collect(),
        Some((6, 1)),
    );
    let (text, clean) = many.summary();
    assert_eq!(text, "done 6 · cleaned 1 · kept 4 · 1 already gone");
    assert!(!clean);

    assert_eq!(
        run(vec![run_row(5, cleaned())], None).summary(),
        ("done T5 · cleaned".to_string(), true)
    );
    assert_eq!(
        run(vec![run_row(5, kept("uncommitted changes"))], None).summary(),
        ("done T5 · kept (uncommitted changes)".to_string(), false)
    );
}

#[test]
fn a_clean_cleanup_summary_expires_and_one_that_kept_anything_stays() {
    let mut model = BoardModel::from_tasks(Vec::new(), None);
    model.post_cleanup_summary("done 5 · cleaned 5".into(), true);
    assert!(!model.message_is_sticky());
    model.chrome.expires_at = Some(Instant::now());
    model.expire_ephemeral_message();
    assert_eq!(model.message(), None);

    model.post_cleanup_summary(
        "done 5 · cleaned 4 · kept T164 (uncommitted changes)".into(),
        false,
    );
    model.expire_ephemeral_message();
    assert_eq!(
        model.message(),
        Some("done 5 · cleaned 4 · kept T164 (uncommitted changes)")
    );
    assert!(model.message_is_sticky());
}

#[test]
fn an_expired_clean_summary_never_restores_a_busy_refusal() {
    let mut model = BoardModel::from_tasks(Vec::new(), None);
    model.set_message(CLEANUP_BUSY);
    model.post_cleanup_summary("done 2 · cleaned 2".into(), true);
    assert_eq!(model.message(), Some("done 2 · cleaned 2"));
    model.chrome.expires_at = Some(Instant::now());
    model.expire_ephemeral_message();
    assert_eq!(model.message(), None);
}

#[test]
fn a_quit_waiting_on_cleanup_is_due_once_the_run_ends_or_its_bound_passes() {
    let mut model = BoardModel::from_tasks(Vec::new(), None);
    let mut unfinished = run(vec![run_row(1, CleanupRowState::Removing)], None);
    unfinished.settled = false;
    model.begin_cleanup_run(unfinished);
    model.begin_quit_after_cleanup();
    assert_eq!(model.message(), Some("finishing cleanup…"));
    assert!(!model.quit_after_cleanup_due());
    model.quit_after_cleanup = Some(Instant::now());
    assert!(
        model.quit_after_cleanup_due(),
        "bounded: a stuck host never pins the board"
    );
    model.quit_after_cleanup = Some(Instant::now() + QUIT_CLEANUP_BOUND);
    model.finish_cleanup_run();
    assert!(model.quit_after_cleanup_due());
}

fn loading_picker(request: Uuid, ids: Vec<Uuid>) -> ListPickerState {
    ListPickerState {
        kind: ListPickerKind::Base,
        tab: FilterTab::Threads,
        options: vec![
            BoardModel::default_base_option("default".into()),
            ListPickerOption {
                label: REFRESHING_BRANCHES.into(),
                count: None,
                value: ListPickerValue::Unavailable,
            },
        ],
        selected: 0,
        query: String::new(),
        assignee_target: None,
        on_target: None,
        base_target: Some(BasePickerTarget {
            ids,
            edit_draft: false,
            request,
            project: Repository::Here("/repos/picker".into()),
            current: None,
            selection_pending: true,
        }),
        after_target: None,
        env_target: None,
        checkout_target: None,
        active: None,
        tabs: None,
    }
}

#[test]
fn delayed_base_picker_result_cannot_replace_reopened_generation_or_target() {
    let id = Uuid::new_v4();
    for ids in [vec![id], vec![Uuid::new_v4()], Vec::new()] {
        let mut model = BoardModel::from_domain(&DomainState::new(), None);
        let old_request = Uuid::new_v4();
        model
            .ui
            .open_picker(loading_picker(old_request, vec![id]), PickerReturn::Board);
        let mailbox = Arc::clone(&model.base_picker_results);
        let (release, wait) = std::sync::mpsc::channel();
        let worker = std::thread::spawn(move || {
            wait.recv().unwrap();
            mailbox.lock().unwrap().push(BasePickerResult {
                request: old_request,
                project: Repository::Here("/repos/picker".into()),
                branches: Ok((vec!["stale".into()], None)),
                default: "stale-default".into(),
            });
        });
        model.cancel_list_picker();
        let new_request = Uuid::new_v4();
        model.ui.open_picker(
            loading_picker(new_request, ids.clone()),
            PickerReturn::Board,
        );
        model.list_picker_query_insert_text("release");
        model
            .base_picker_results
            .lock()
            .unwrap()
            .push(BasePickerResult {
                request: new_request,
                project: Repository::Here("/repos/picker".into()),
                branches: Ok((vec!["main".into(), "release".into()], None)),
                default: "main".into(),
            });
        assert!(model.poll_base_picker_results());
        assert_eq!(model.list_picker_query(), Some("release"));
        assert_eq!(
            model.selected_list_picker_option().unwrap().1.value,
            ListPickerValue::Base(Some("release".into()))
        );
        assert_eq!(
            model
                .ui
                .picker_state()
                .unwrap()
                .base_target
                .as_ref()
                .unwrap()
                .ids,
            ids
        );
        release.send(()).unwrap();
        worker.join().unwrap();
        assert!(!model.poll_base_picker_results());
        assert_eq!(
            model.selected_list_picker_option().unwrap().1.value,
            ListPickerValue::Base(Some("release".into()))
        );
        assert!(!model
            .ui
            .picker_state()
            .unwrap()
            .options
            .iter()
            .any(|option| option.label.contains("stale")));
    }
}

#[test]
fn base_picker_refreshes_when_its_fetch_lands_during_the_cached_snapshot() {
    let mut model = BoardModel::from_domain(&DomainState::new(), None);
    let project = PathBuf::from(format!("/repos/race-{}", Uuid::new_v4()));
    let fetched = std::cell::Cell::new(false);
    model.open_base_picker_from(
        vec![Uuid::new_v4()],
        None,
        Repository::Here(project),
        false,
        "main".into(),
        |_| fetched.get(),
        |_| {
            // The worker's fetch completes while the pre-fetch refs are being read.
            fetched.set(true);
            Ok(vec!["main".into()])
        },
    );
    let labels: Vec<_> = model
        .visible_list_picker_options()
        .into_iter()
        .map(|(_, option)| option.label)
        .collect();
    assert_eq!(
        labels.last().map(String::as_str),
        Some(REFRESHING_BRANCHES),
        "a refresh is subscribed for the pre-fetch snapshot"
    );
}

#[test]
fn base_picker_rejects_another_projects_result_even_with_current_request() {
    let mut model = BoardModel::from_domain(&DomainState::new(), None);
    let request = Uuid::new_v4();
    model.ui.open_picker(
        loading_picker(request, vec![Uuid::new_v4()]),
        PickerReturn::Board,
    );
    model
        .base_picker_results
        .lock()
        .unwrap()
        .push(BasePickerResult {
            request,
            project: Repository::Here("/repos/different".into()),
            branches: Ok((vec!["wrong-project".into()], None)),
            default: "wrong-default".into(),
        });
    assert!(!model.poll_base_picker_results());
    assert_eq!(
        model.visible_list_picker_options()[1].1.label,
        REFRESHING_BRANCHES
    );
}

#[test]
fn base_picker_results_preserve_selection_and_show_disabled_warnings() {
    let mut model = BoardModel::from_domain(&DomainState::new(), None);
    let request = Uuid::new_v4();
    let mut picker = loading_picker(request, vec![Uuid::new_v4()]);
    picker.base_target.as_mut().unwrap().current = Some("release".into());
    model.ui.open_picker(picker, PickerReturn::Board);
    model
        .base_picker_results
        .lock()
        .unwrap()
        .push(BasePickerResult {
            request,
            project: Repository::Here("/repos/picker".into()),
            branches: Ok((
                vec!["main".into(), "release".into()],
                Some("offline: using cached refs".into()),
            )),
            default: "main".into(),
        });
    assert!(model.poll_base_picker_results());
    assert_eq!(
        model.selected_list_picker_option().unwrap().1.value,
        ListPickerValue::Base(Some("release".into()))
    );
    model.move_list_picker(true);
    assert_eq!(
        model.selected_list_picker_option().unwrap().1.value,
        ListPickerValue::Base(None)
    );
    assert!(!model.select_list_picker_option(3));
    assert_eq!(model.list_picker_selected(), 0);
    model.cancel_list_picker();
    model
        .base_picker_results
        .lock()
        .unwrap()
        .push(BasePickerResult {
            request,
            project: Repository::Here("/repos/picker".into()),
            branches: Err("failed".into()),
            default: "default".into(),
        });
    assert!(!model.poll_base_picker_results());
    assert!(model.ui.picker.is_none());
}

const REPO_A: &str = "/repos/a";
const REPO_B: &str = "/repos/b";

fn project(path: &str) -> TaskScope {
    TaskScope::Project {
        path: path.to_string(),
    }
}

fn create(domain: &mut DomainState, title: &str, scope: TaskScope) -> Uuid {
    domain
        .create(title, None, scope, ProvenanceOrigin::Manual, None)
        .expect("create")
}

#[test]
fn ephemeral_status_clears_after_deadline() {
    let mut model = BoardModel::from_tasks(Vec::new(), None);
    model.set_ephemeral_message("copied", std::time::Duration::from_millis(1));
    assert_eq!(model.message(), Some("copied"));
    std::thread::sleep(std::time::Duration::from_millis(5));
    model.expire_ephemeral_message();
    assert!(model.message().is_none());
    assert!(model.chrome.expires_at.is_none());
}

#[test]
fn delete_notice_clears_after_its_deadline_but_the_undo_hint_stays() {
    let mut domain = DomainState::new();
    let id = create(&mut domain, "doomed", TaskScope::Global);
    let mut model = BoardModel::from_domain(&domain, None);
    domain.soft_delete(id).expect("delete");
    model.arm_delete_notice(Some("T1"), "doomed");
    model.chrome.undo_hint = domain.last_undo().cloned();
    model.sync_from_domain(&domain);

    model.expire_delete_notice();
    assert_eq!(model.delete_notice(), Some("doomed"), "not yet due");

    model.chrome.delete_expires_at = Some(Instant::now() - std::time::Duration::from_secs(1));
    model.expire_delete_notice();
    assert!(model.delete_notice().is_none());
    assert!(model.delete_notice_label().is_none());
    assert!(
        model.undo_hint_live(),
        "the footer keeps offering undo while the delete's entry is live"
    );
}

#[test]
fn ephemeral_toast_restores_sticky_save_recovery_banner() {
    let mut model = BoardModel::from_tasks(Vec::new(), None);
    model.set_message("save failed: disk full · Retry or Cancel");
    model.set_ephemeral_message("copied", std::time::Duration::from_millis(1));
    assert_eq!(model.message(), Some("copied"));
    std::thread::sleep(std::time::Duration::from_millis(5));
    model.expire_ephemeral_message();
    assert_eq!(
        model.message(),
        Some("save failed: disk full · Retry or Cancel"),
        "sticky banner must return after the toast, not vanish"
    );
    assert!(model.chrome.expires_at.is_none());
}

#[test]
fn sticky_status_survives_expire_tick() {
    let mut model = BoardModel::from_tasks(Vec::new(), None);
    model.set_message("save failed");
    model.expire_ephemeral_message();
    assert_eq!(model.message(), Some("save failed"));
}

#[test]
fn shift_f_folds_every_group_in_view_then_unfolds_them_all() {
    let mut domain = DomainState::new();
    let task_a = create(&mut domain, "task-a", project(REPO_A));
    create(&mut domain, "task-b", project(REPO_B));
    let started = create(&mut domain, "task-c", TaskScope::Global);
    domain
        .set_status(started, HumanStatus::Started)
        .expect("start");
    domain.archive_task(task_a).expect("archive");

    let mut model = BoardModel::from_domain(&domain, Some(PathBuf::from(REPO_B)));
    model.set_board_scope(ProjectScopeOption::Home);
    model.desk_layout.group = GroupBy::Project;
    model.drawer_open = true;
    let header = model.queue_view().sections[0].groups[0].header_id;

    // The archived group starts folded but the sub-group is open: fold everything.
    assert!(model.toggle_all_folds());
    assert!(model.desk_layout.folded.contains(&header));
    assert!(model.archived_collapsed);
    assert!(model.visible_ids().contains(&header));

    assert!(model.toggle_all_folds());
    assert!(model.desk_layout.folded.is_empty());
    assert!(!model.archived_collapsed);
    assert!(
        model.visible_ids().contains(&header),
        "an unfolded sub-header stays selectable"
    );
}

#[test]
fn nav_tabs_never_shift_meaning_and_slot_two_without_a_project_opens_nothing_here() {
    let mut domain = DomainState::new();
    create(&mut domain, "task-a", project(REPO_A));

    let mut model = BoardModel::from_domain(&domain, Some(PathBuf::from(REPO_A)));
    assert_eq!(
        model.nav_tab(),
        NavTab::ProjectBoard,
        "startup in a repo opens slot 2"
    );

    assert!(model.select_nav_tab(NavTab::Desk));
    assert_eq!(model.nav_tab(), NavTab::Desk);
    assert_eq!(model.selected_project(), Some(Path::new(REPO_A)));
    assert!(model.select_nav_tab(NavTab::Projects));
    assert_eq!(model.nav_tab(), NavTab::Projects);
    assert!(model.select_nav_tab(NavTab::ProjectBoard));
    assert_eq!(model.nav_tab(), NavTab::ProjectBoard);
    assert_eq!(model.selected_project(), Some(Path::new(REPO_A)));
    assert!(model.select_nav_tab(NavTab::Desk));
    assert!(model.select_nav_tab(NavTab::Projects));
    assert!(model.select_nav_tab(NavTab::ProjectBoard));
    assert_eq!(model.nav_tab(), NavTab::ProjectBoard);
    model.set_selected_project(Some(PathBuf::from(REPO_B)));
    model.select_nav_tab(NavTab::Desk);
    assert!(model.select_nav_tab(NavTab::ProjectBoard));
    assert_eq!(model.selected_project(), Some(Path::new(REPO_B)));
}

#[test]
fn switching_projects_clears_the_local_thread_filter() {
    let mut domain = DomainState::new();
    create(&mut domain, "task-a", project(REPO_A));
    create(&mut domain, "task-b", project(REPO_B));

    let mut model = BoardModel::from_domain(&domain, Some(PathBuf::from(REPO_A)));
    model.filter.thread = ThreadFilter::Named("release".to_string());
    model.set_selected_project(Some(PathBuf::from(REPO_B)));
    assert_eq!(
        model.thread_filter(),
        &ThreadFilter::All,
        "the thread filter belongs to one project board; switching clears it"
    );

    // Same project again: the filter survives.
    model.filter.thread = ThreadFilter::Without;
    model.set_selected_project(Some(PathBuf::from(REPO_B)));
    assert_eq!(model.thread_filter(), &ThreadFilter::Without);
}

#[test]
fn picker_desk_choice_lands_on_the_desk_tab_not_the_index() {
    let mut domain = DomainState::new();
    create(&mut domain, "task-a", project(REPO_A));

    let mut model = BoardModel::from_domain(&domain, Some(PathBuf::from(REPO_A)));
    model.set_selected_project(Some(PathBuf::from(REPO_B)));
    model.set_selected_project(None);
    assert_eq!(model.nav_tab(), NavTab::Desk);
}

#[test]
fn projects_index_cursor_moves_within_the_visible_rows() {
    let mut domain = DomainState::new();
    create(&mut domain, "task-a", project("/repos/alpha"));
    create(&mut domain, "task-b", project("/repos/beta"));

    let mut model = BoardModel::from_domain(&domain, None);
    model.board_location = BoardLocation::Projects;
    assert_eq!(model.project_rows().len(), 2);
    assert!(model.move_projects_cursor(true));
    assert_eq!(model.projects_cursor(), 1);
    assert!(model.move_projects_cursor(true));
    assert_eq!(model.projects_cursor(), 0, "the index cursor wraps");
    assert!(model.move_projects_cursor(false));
    assert_eq!(model.projects_cursor(), 1);

    // Search narrows the rows and the cursor clamps.
    model.search_query = "beta".to_string();
    assert_eq!(model.project_rows().len(), 1);
    assert_eq!(model.projects_cursor(), 0);
    assert_eq!(
        model.selected_project_row().expect("row").path,
        "/repos/beta"
    );
    model.search_query = "zzz".to_string();
    assert!(model.project_rows().is_empty());
    assert!(model.selected_project_row().is_none());
}

#[test]
fn thread_filter_picker_options_come_from_this_project_only() {
    let mut domain = DomainState::new();
    let a = create(&mut domain, "a1", project(REPO_A));
    domain
        .edit(a, "a1", None, project(REPO_A), Some("nav".to_string()))
        .expect("thread");
    let b = create(&mut domain, "b1", project(REPO_B));
    domain
        .edit(b, "b1", None, project(REPO_B), Some("other".to_string()))
        .expect("thread");

    let mut model = BoardModel::from_domain(&domain, Some(PathBuf::from(REPO_A)));
    model.open_thread_filter_picker();
    let options = model.visible_list_picker_options();
    let labels: Vec<&str> = options
        .iter()
        .map(|(_, option)| option.label.as_str())
        .collect();
    assert_eq!(
        labels,
        vec!["all", "#nav", "Without a thread"],
        "another project's thread must not offer itself here"
    );
    assert_eq!(model.list_picker_kind(), Some(ListPickerKind::ThreadFilter));
}

#[cfg(unix)]
#[test]
fn thread_filter_picker_matches_equivalent_project_aliases() {
    use std::fs;
    use std::os::unix::fs::symlink;
    let root = std::env::temp_dir().join(format!("tsk-thread-alias-{}", std::process::id()));
    let real = root.join("real");
    let alias = root.join("alias");
    fs::create_dir_all(&real).expect("real");
    symlink(&real, &alias).expect("alias");
    let mut domain = DomainState::new();
    let id = create(
        &mut domain,
        "aliased",
        project(alias.to_string_lossy().as_ref()),
    );
    domain
        .edit(
            id,
            "aliased",
            None,
            project(alias.to_string_lossy().as_ref()),
            Some("nav".into()),
        )
        .expect("thread");
    let mut model = BoardModel::from_domain(&domain, Some(real));
    model.open_thread_filter_picker();
    assert!(model
        .visible_list_picker_options()
        .iter()
        .any(|(_, option)| option.label == "#nav"));
    let _ = fs::remove_dir_all(root);
}

/// When the board sits on the alias spelling that dedupe would drop,
/// the selector keeps that spelling and highlights it instead of falling back to Home.
#[cfg(unix)]
#[test]
fn project_selector_keeps_and_highlights_the_current_alias_spelling() {
    use std::fs;
    use std::os::unix::fs::symlink;
    use std::sync::atomic::{AtomicU64, Ordering};
    static SEQ: AtomicU64 = AtomicU64::new(0);
    let root = std::env::temp_dir().join(format!(
        "tsk-t152-highlight-{}-{}",
        std::process::id(),
        SEQ.fetch_add(1, Ordering::Relaxed)
    ));
    let real = root.join("alpha");
    let alias = root.join("link").join("alpha");
    fs::create_dir_all(&real).expect("real");
    fs::create_dir_all(root.join("link")).expect("link parent");
    symlink(&real, &alias).expect("alias");
    let mut domain = DomainState::new();
    // `root/alpha` sorts before `root/link/alpha`, so plain first-wins keeps `real`.
    create(&mut domain, "twin", project(&real.to_string_lossy()));
    create(&mut domain, "current", project(&alias.to_string_lossy()));
    let mut model = BoardModel::from_domain(&domain, None);
    model.board_location = BoardLocation::Project(alias.clone());

    crate::ui::board::apply_intent(
        &mut domain,
        &mut model,
        crate::ui::input::BoardIntent::OpenProjectSelector,
        None,
    )
    .expect("open selector");
    let picker = model.ui.project_picker().expect("selector open");
    let projects: Vec<&ProjectScopeOption> = picker
        .options
        .iter()
        .filter(|option| matches!(option, ProjectScopeOption::Project(_)))
        .collect();
    assert_eq!(projects, vec![&ProjectScopeOption::Project(alias.clone())]);
    assert_eq!(
        picker.options[picker.selected],
        ProjectScopeOption::Project(alias)
    );

    let _ = model.ui.take_project_picker();
    model.board_location = BoardLocation::Projects;
    let rows = model.project_rows();
    assert_eq!(rows.len(), 1, "the Projects index lists the twin once");
    let _ = fs::remove_dir_all(root);
}

/// `/tmp/x` and `/private/tmp/x` (any symlink alias) are one project in the board
/// selector and the task page's project dropdown, even when the store holds both.
#[cfg(unix)]
#[test]
fn project_dropdowns_list_symlinked_aliases_once() {
    use std::fs;
    use std::os::unix::fs::symlink;
    use std::sync::atomic::{AtomicU64, Ordering};
    static SEQ: AtomicU64 = AtomicU64::new(0);
    let root = std::env::temp_dir().join(format!(
        "tsk-t152-alias-{}-{}",
        std::process::id(),
        SEQ.fetch_add(1, Ordering::Relaxed)
    ));
    let real = root.join("alpha");
    let alias = root.join("link").join("alpha");
    fs::create_dir_all(&real).expect("real");
    fs::create_dir_all(root.join("link")).expect("link parent");
    symlink(&real, &alias).expect("alias");
    let alias_path = alias.to_string_lossy().into_owned();
    let real_path = real.to_string_lossy().into_owned();
    let mut domain = DomainState::new();
    let stored = create(&mut domain, "stored", project(&alias_path));
    create(&mut domain, "legacy twin", project(&real_path));

    let model = BoardModel::from_domain(&domain, Some(real.clone()));
    let projects = model
        .project_options()
        .into_iter()
        .filter(|option| matches!(option, ProjectScopeOption::Project(_)))
        .count();
    assert_eq!(projects, 1, "selector lists one alpha");

    let task = domain.get(stored).expect("stored task").clone();
    let form = BoardForm::task(
        &task,
        Some(&real),
        domain.tasks(),
        CaptureField::Title,
        &BTreeSet::new(),
        &[],
    );
    let scopes: Vec<&TaskScope> = form
        .scope_options
        .iter()
        .filter(|scope| matches!(scope, TaskScope::Project { .. }))
        .collect();
    assert_eq!(
        scopes,
        vec![&project(&alias_path)],
        "the task keeps its own spelling"
    );
    assert_eq!(form.scope_selected, 0);
    let _ = fs::remove_dir_all(root);
}

#[test]
fn confirming_thread_filter_narrows_and_clearing_restores() {
    let mut domain = DomainState::new();
    let a = create(&mut domain, "a1", project(REPO_A));
    domain
        .edit(a, "a1", None, project(REPO_A), Some("nav".to_string()))
        .expect("thread");
    create(&mut domain, "a2", project(REPO_A));

    let mut model = BoardModel::from_domain(&domain, Some(PathBuf::from(REPO_A)));
    model.open_thread_filter_picker();
    model.move_list_picker(true); // #nav
    let applied = model.confirm_list_picker();
    assert_eq!(
        applied,
        Some(ListPickerValue::ThreadNamed("nav".to_string()))
    );
    assert!(!model.list_picker_open());
    let visible = model.visible_ids();
    assert_eq!(
        visible,
        vec![queue::INBOX_HEADER_ROW_ID, a],
        "the filter narrows the board across statuses"
    );

    // Re-opening highlights the active filter; step back to All tasks and confirm.
    model.open_thread_filter_picker();
    model.move_list_picker(false);
    let applied = model.confirm_list_picker();
    assert_eq!(applied, Some(ListPickerValue::ThreadAll));
    assert_eq!(model.visible_ids().len(), 3);
}

#[test]
fn projects_view_picker_lists_cross_project_threads() {
    let mut domain = DomainState::new();
    let a = create(&mut domain, "a1", project(REPO_A));
    domain
        .edit(a, "a1", None, project(REPO_A), Some("release".to_string()))
        .expect("thread");
    create(&mut domain, "b1", project(REPO_B));

    let mut model = BoardModel::from_domain(&domain, None);
    model.board_location = BoardLocation::Projects;
    model.open_projects_view_picker();
    let labels: Vec<String> = model
        .visible_list_picker_options()
        .iter()
        .map(|(_, option)| option.label.clone())
        .collect();
    assert_eq!(labels, vec!["Overview", "#release"]);

    model.move_list_picker(true);
    assert_eq!(
        model.confirm_list_picker(),
        Some(ListPickerValue::ProjectsThread("release".to_string()))
    );
    assert!(
        model
            .queue_view()
            .sections
            .iter()
            .any(|section| section.task_ids.contains(&a)),
        "the thread view shows the matching task from any project"
    );

    // Re-opening highlights the active view; step back to Overview and confirm.
    model.open_projects_view_picker();
    model.move_list_picker(false);
    assert_eq!(
        model.confirm_list_picker(),
        Some(ListPickerValue::ProjectsOverview)
    );
    assert_eq!(model.projects_view(), &ProjectsView::Overview);
    assert!(!model.project_rows().is_empty());
}

fn labels(model: &BoardModel) -> Vec<String> {
    model
        .visible_list_picker_options()
        .into_iter()
        .map(|(_, option)| option.label)
        .collect()
}

fn assign(domain: &mut DomainState, id: Uuid, name: &str) {
    domain.assign(id, Some(name.into())).expect("assign");
}

fn thread(domain: &mut DomainState, id: Uuid, title: &str, scope: TaskScope, name: &str) {
    domain
        .edit(id, title, None, scope, Some(name.to_string()))
        .expect("thread");
}

#[test]
fn filter_picker_tab_switches_between_threads_and_assignees() {
    let mut domain = DomainState::new();
    let a = create(&mut domain, "a1", project(REPO_A));
    thread(&mut domain, a, "a1", project(REPO_A), "nav");
    assign(&mut domain, a, "claude");
    // A removed profile still on a task is listed so its tasks can be found.
    let gone = create(&mut domain, "a2", project(REPO_A));
    assign(&mut domain, gone, "retired");
    create(&mut domain, "a3", project(REPO_A));
    let other = create(&mut domain, "b1", project(REPO_B));
    assign(&mut domain, other, "elsewhere");

    let mut model = BoardModel::from_domain(&domain, Some(PathBuf::from(REPO_A)));
    model.agent_names = vec!["claude".to_string(), "pi".to_string()];
    model.open_thread_filter_picker();
    assert_eq!(model.list_picker_tab(), Some(FilterTab::Threads));
    assert_eq!(labels(&model), vec!["all", "#nav", "Without a thread"]);
    assert_eq!(model.list_picker_active(), Some(0), "all is marked");

    model.list_picker_query_insert('n');
    assert!(model.switch_list_picker_tab(None, true));
    assert_eq!(model.list_picker_tab(), Some(FilterTab::Assignees));
    assert_eq!(model.list_picker_query(), Some(""), "the query is per tab");
    assert_eq!(
        labels(&model),
        vec!["all", "@claude", "@pi", "@retired", "unassigned"],
        "profiles in config order, then removed names, then unassigned"
    );
    let counts: Vec<Option<usize>> = model
        .visible_list_picker_options()
        .into_iter()
        .map(|(_, option)| option.count)
        .collect();
    assert_eq!(counts, vec![Some(3), Some(1), Some(0), Some(1), Some(1)]);

    // Typing filters the current tab only.
    model.list_picker_query_insert_text("un");
    assert_eq!(labels(&model), vec!["unassigned"]);

    assert!(model.switch_list_picker_tab(None, true));
    assert_eq!(model.list_picker_tab(), Some(FilterTab::Threads));
    assert_eq!(labels(&model), vec!["all", "#nav", "Without a thread"]);
}

#[test]
fn thread_and_assignee_filters_combine_and_all_clears_one_tab_only() {
    let mut domain = DomainState::new();
    let both = create(&mut domain, "both", project(REPO_A));
    thread(&mut domain, both, "both", project(REPO_A), "release");
    assign(&mut domain, both, "claude");
    let thread_only = create(&mut domain, "thread only", project(REPO_A));
    thread(
        &mut domain,
        thread_only,
        "thread only",
        project(REPO_A),
        "release",
    );
    let assignee_only = create(&mut domain, "assignee only", project(REPO_A));
    assign(&mut domain, assignee_only, "claude");

    let mut model = BoardModel::from_domain(&domain, Some(PathBuf::from(REPO_A)));
    model.agent_names = vec!["claude".to_string()];
    let tasks = |model: &BoardModel| -> BTreeSet<Uuid> {
        model
            .visible_ids()
            .into_iter()
            .filter(|id| *id != queue::INBOX_HEADER_ROW_ID)
            .collect()
    };

    model.open_thread_filter_picker();
    model.move_list_picker(true); // #release
    assert_eq!(
        model.confirm_list_picker(),
        Some(ListPickerValue::ThreadNamed("release".to_string()))
    );
    model.open_thread_filter_picker();
    model.switch_list_picker_tab(Some(FilterTab::Assignees), true);
    model.move_list_picker(true); // @claude
    assert_eq!(
        model.confirm_list_picker(),
        Some(ListPickerValue::AssigneeFilterNamed("claude".to_string()))
    );
    assert_eq!(tasks(&model), BTreeSet::from([both]), "thread AND assignee");
    assert_eq!(model.board_filter().label(), "#release @claude");

    // Reopening marks the active choice in each tab.
    model.open_thread_filter_picker();
    assert_eq!(model.list_picker_active(), Some(1));
    assert_eq!(model.list_picker_selected(), 1);
    model.switch_list_picker_tab(None, true);
    assert_eq!(model.list_picker_active(), Some(1));

    // `all` on the assignees tab clears only the assignee choice.
    model.move_list_picker(false);
    assert_eq!(
        model.confirm_list_picker(),
        Some(ListPickerValue::AssigneeFilterAll)
    );
    assert_eq!(
        model.thread_filter(),
        &ThreadFilter::Named("release".into())
    );
    assert_eq!(tasks(&model), BTreeSet::from([both, thread_only]));
    assert_eq!(model.board_filter().label(), "#release");

    // And `all` on the threads tab clears only the thread choice.
    model.open_thread_filter_picker();
    model.switch_list_picker_tab(Some(FilterTab::Assignees), true);
    model.move_list_picker(true);
    model.confirm_list_picker();
    model.open_thread_filter_picker();
    model.move_list_picker(false);
    assert_eq!(
        model.confirm_list_picker(),
        Some(ListPickerValue::ThreadAll)
    );
    assert_eq!(
        model.assignee_filter(),
        &AssigneeFilter::Named("claude".into())
    );
    assert_eq!(tasks(&model), BTreeSet::from([both, assignee_only]));
    assert_eq!(model.board_filter().label(), "@claude");
}

#[test]
fn unassigned_and_removed_profile_filters_narrow_the_board() {
    let mut domain = DomainState::new();
    let retired = create(&mut domain, "retired", project(REPO_A));
    assign(&mut domain, retired, "retired");
    let free = create(&mut domain, "free", project(REPO_A));
    let mut model = BoardModel::from_domain(&domain, Some(PathBuf::from(REPO_A)));
    let tasks = |model: &BoardModel| -> Vec<Uuid> {
        model
            .visible_ids()
            .into_iter()
            .filter(|id| *id != queue::INBOX_HEADER_ROW_ID)
            .collect()
    };

    model.open_thread_filter_picker();
    model.switch_list_picker_tab(None, true);
    assert_eq!(labels(&model), vec!["all", "@retired", "unassigned"]);
    model.move_list_picker(false); // unassigned
    assert_eq!(
        model.confirm_list_picker(),
        Some(ListPickerValue::AssigneeFilterUnassigned)
    );
    assert_eq!(tasks(&model), vec![free]);
    assert_eq!(model.board_filter().label(), "unassigned");

    model.open_thread_filter_picker();
    model.switch_list_picker_tab(None, true);
    // The cursor reopens on the active `unassigned`; one up is @retired.
    model.move_list_picker(false);
    assert_eq!(
        model.confirm_list_picker(),
        Some(ListPickerValue::AssigneeFilterNamed("retired".to_string()))
    );
    assert_eq!(tasks(&model), vec![retired]);
}

#[test]
fn switching_projects_clears_the_assignee_filter_too() {
    let domain = DomainState::new();
    let mut model = BoardModel::from_domain(&domain, Some(PathBuf::from(REPO_A)));
    model.filter.assignee = AssigneeFilter::Named("claude".to_string());
    model.switch_location(BoardLocation::Project(PathBuf::from(REPO_B)));
    assert!(model.board_filter().is_all());
}

#[test]
fn projects_view_picker_offers_assignee_views_across_projects() {
    let mut domain = DomainState::new();
    let a = create(&mut domain, "a1", project(REPO_A));
    assign(&mut domain, a, "claude");
    let b = create(&mut domain, "b1", project(REPO_B));
    assign(&mut domain, b, "claude");
    let desk = create(&mut domain, "desk", TaskScope::Global);
    assign(&mut domain, desk, "claude");
    let done = create(&mut domain, "done", project(REPO_A));
    assign(&mut domain, done, "claude");
    domain.set_status(done, HumanStatus::Done).expect("done");
    let mine = create(&mut domain, "pi task", project(REPO_A));
    assign(&mut domain, mine, "pi");
    create(&mut domain, "unassigned", project(REPO_A));

    let mut model = BoardModel::from_domain(&domain, None);
    model.agent_names = vec!["claude".to_string(), "pi".to_string()];
    model.board_location = BoardLocation::Projects;
    model.open_projects_view_picker();
    assert_eq!(model.list_picker_tab(), Some(FilterTab::Threads));
    assert_eq!(labels(&model), vec!["Overview"]);
    model.switch_list_picker_tab(None, true);
    assert_eq!(
        labels(&model),
        vec!["@claude", "@pi"],
        "no unassigned view on the overview"
    );
    assert_eq!(
        model.list_picker_active(),
        None,
        "Overview is on the other tab"
    );
    assert_eq!(
        model.confirm_list_picker(),
        Some(ListPickerValue::ProjectsAssignee("claude".to_string()))
    );
    assert_eq!(
        model.projects_view(),
        &ProjectsView::Assignee("claude".to_string())
    );
    let view = model.queue_view();
    let shown: BTreeSet<Uuid> = view
        .sections
        .iter()
        .flat_map(|section| section.task_ids.iter().copied())
        .collect();
    assert_eq!(
        shown,
        BTreeSet::from([a, b, desk]),
        "every scope, assignee only, done stays in the closed drawer"
    );
    assert!(view
        .sections
        .iter()
        .all(|section| section.project_label.is_none()));

    // The drawer behaves as in the thread view: opening it lists the done task.
    model.drawer_open = true;
    assert!(model
        .queue_view()
        .sections
        .iter()
        .any(|section| section.kind == SectionKind::Done && section.task_ids == [done]));

    // An `@name` view reopens on its own tab with its row marked.
    model.open_projects_view_picker();
    assert_eq!(model.list_picker_tab(), Some(FilterTab::Assignees));
    assert_eq!(model.list_picker_active(), Some(0));
    model.switch_list_picker_tab(None, true);
    assert_eq!(
        model.confirm_list_picker(),
        Some(ListPickerValue::ProjectsOverview)
    );
    assert_eq!(model.projects_view(), &ProjectsView::Overview);
}

#[test]
fn tab_in_an_untabbed_picker_still_moves_its_selection() {
    let mut domain = DomainState::new();
    let id = create(&mut domain, "a1", project(REPO_A));
    let mut model = BoardModel::from_domain(&domain, Some(PathBuf::from(REPO_A)));
    model.agent_names = vec!["claude".to_string(), "pi".to_string()];
    model.open_assignee_picker(vec![id], None);
    assert_eq!(model.list_picker_tab(), None);
    crate::ui::board::apply_intent(
        &mut domain,
        &mut model,
        BoardIntent::ListPickerTabNext,
        None,
    )
    .expect("tab");
    assert_eq!(model.list_picker_selected(), 1, "Tab moves to @pi");
    crate::ui::board::apply_intent(
        &mut domain,
        &mut model,
        BoardIntent::ListPickerTabPrev,
        None,
    )
    .expect("shift+tab");
    assert_eq!(model.list_picker_selected(), 0);
}

#[test]
fn filter_change_clears_marks_and_reanchors_on_a_painted_row() {
    let mut domain = DomainState::new();
    let kept = create(&mut domain, "kept", project(REPO_A));
    assign(&mut domain, kept, "claude");
    let hidden = create(&mut domain, "hidden", project(REPO_A));
    let mut model = BoardModel::from_domain(&domain, Some(PathBuf::from(REPO_A)));
    model.agent_names = vec!["claude".to_string()];
    model.retarget_selection(Some(hidden), SelectionRetarget::Reanchor);
    assert!(model.mark_selected());
    assert_eq!(model.marked_count(), 1);

    crate::ui::board::apply_intent(
        &mut domain,
        &mut model,
        BoardIntent::OpenThreadFilterPicker,
        None,
    )
    .expect("open");
    for intent in [
        BoardIntent::ListPickerTabNext,
        BoardIntent::ListPickerNext,
        BoardIntent::ConfirmListPicker,
    ] {
        crate::ui::board::apply_intent(&mut domain, &mut model, intent, None).expect("filter");
    }
    assert_eq!(
        model.assignee_filter(),
        &AssigneeFilter::Named("claude".into())
    );
    assert_eq!(model.marked_count(), 0, "a filter change clears marks");
    let selected = model.selection_id.expect("selection");
    assert!(
        model.visible_ids().contains(&selected),
        "selection rests on a painted row"
    );
    assert_ne!(selected, hidden);
}

#[test]
fn sync_from_domain_reanchors_by_prior_order_not_new_order() {
    let mut domain = DomainState::new();
    let t1 = create(&mut domain, "task-1", project(REPO_A));
    let t2 = create(&mut domain, "task-2", project(REPO_A));
    let t3 = create(&mut domain, "task-3", project(REPO_A));
    let t4 = create(&mut domain, "task-4", project(REPO_A));

    let mut model = BoardModel::from_domain(&domain, Some(PathBuf::from(REPO_A)));
    model.selection_id = Some(t3);

    // One sync carries both an external removal of the rows before the selection
    // (t1, t2 gone) and the local completion of the selection itself (t3 done).
    domain.soft_delete(t2).expect("soft delete");
    domain.soft_delete(t1).expect("soft delete");
    domain.set_status(t3, HumanStatus::Done).expect("status");
    model.sync_from_domain(&domain);

    assert_eq!(
        model.selected_id(),
        Some(t4),
        "selection must reanchor to the old-order neighbor, not the first new row"
    );
}

#[test]
fn projects_sync_reanchors_preview_by_path_when_a_project_is_inserted_before_it() {
    let mut domain = DomainState::new();
    create(&mut domain, "alpha task", project(REPO_A));
    create(&mut domain, "beta task", project(REPO_B));

    let mut model = BoardModel::from_domain(&domain, None);
    model.board_location = BoardLocation::Projects;
    model.projects_selected = 1;
    model.wide_stage = WideStage::Split;
    assert_eq!(
        model.selected_project_row().map(|row| row.path),
        Some(REPO_B.into())
    );
    assert!(model.bind_project_preview());

    // An external writer adds a project that sorts before the selected project. The preview
    // must stay on /repos/b, not follow the old numeric cursor at index 1.
    create(&mut domain, "before both", project("/repos/0"));
    model.sync_from_domain(&domain);

    assert_eq!(
        model.selected_project_row().map(|row| row.path),
        Some(REPO_B.into())
    );
    assert_eq!(
        model.right_seat().and_then(BoardModel::active_project),
        Some(Path::new(REPO_B))
    );
}

#[test]
fn an_update_notice_that_lands_with_a_preview_open_reaches_the_right_seat() {
    let mut domain = DomainState::new();
    create(&mut domain, "alpha task", project(REPO_A));

    let mut model = BoardModel::from_domain(&domain, None);
    model.board_location = BoardLocation::Projects;
    model.wide_stage = WideStage::Split;
    assert!(model.bind_project_preview());
    assert_eq!(model.right_seat().and_then(BoardModel::update_notice), None);

    model.set_update_notice(Some("v99.0.0 available, run tsk update".into()));
    assert_eq!(
        model.right_seat().and_then(BoardModel::update_notice),
        Some("v99.0.0 available, run tsk update")
    );
}

#[test]
fn dirty_project_preview_sync_reanchors_cursor_without_stale_domain() {
    let mut domain = DomainState::new();
    let alpha = create(&mut domain, "alpha task", project(REPO_A));
    create(&mut domain, "beta task", project(REPO_B));

    let mut model = BoardModel::from_domain(&domain, None);
    model.board_location = BoardLocation::Projects;
    model.wide_stage = WideStage::Split;
    assert_eq!(
        model.selected_project_row().map(|row| row.path),
        Some(REPO_A.into())
    );
    assert!(model.bind_project_preview());
    model.wide_stage = WideStage::Rail;

    let right = model.right_seat.as_deref_mut().expect("preview seat");
    let task = right.snapshot.task(alpha).expect("preview task").clone();
    let mut form = BoardForm::task(
        &task,
        right.this_repo.as_deref(),
        right.snapshot.tasks(),
        CaptureField::Title,
        right.snapshot.archived_projects(),
        &right.agent_names,
    );
    form.editing = true;
    form.title.insert_char('!');
    right.form = Some(form);
    right.set_page(PageFocus::Field(CaptureField::Title, FieldState::Edit));
    assert!(model.has_unsaved_work());

    domain.soft_delete(alpha).expect("remove alpha");
    model.sync_from_domain(&domain);

    assert_eq!(model.snapshot.tasks(), domain.tasks());
    assert_eq!(
        model.selected_project_row().map(|row| row.path),
        Some(REPO_B.into())
    );
    assert_eq!(
        model.right_seat().and_then(BoardModel::active_project),
        Some(Path::new(REPO_A))
    );
    assert!(model.right_seat().is_some_and(BoardModel::has_unsaved_work));
    assert_eq!(model.message(), Some(DIRTY_TASK_SWITCH_REFUSAL));

    model
        .right_seat
        .as_deref_mut()
        .expect("preview seat")
        .set_message("keep this message");
    model.sync_from_domain(&domain);
    assert_eq!(model.snapshot.tasks(), domain.tasks());
    assert_eq!(
        model.right_seat().and_then(BoardModel::active_project),
        Some(Path::new(REPO_A))
    );
    assert_eq!(model.message(), Some("keep this message"));
}

#[test]
fn leaving_project_preview_clears_ephemeral_chrome_but_retains_the_session() {
    let mut domain = DomainState::new();
    let id = create(&mut domain, "preview task", project(REPO_A));
    create(&mut domain, "other project", project(REPO_B));

    let mut model = BoardModel::from_domain(&domain, None);
    model.board_location = BoardLocation::Projects;
    model.wide_stage = WideStage::Split;
    assert!(model.bind_project_preview());
    model.wide_stage = WideStage::Rail;
    let project = model
        .right_seat()
        .and_then(BoardModel::active_project)
        .map(Path::to_path_buf);
    let selected = model.right_seat().and_then(BoardModel::selected_id);
    {
        let right = model.right_seat.as_deref_mut().expect("preview seat");
        right.list_scroll.set(3);
        right.chrome.pending_delete = Some(PendingDelete {
            ids: [id].into_iter().collect(),
            bulk: false,
        });
        right.arm_delete_notice(None, "stale delete notice");
        right.set_message("stale preview message");
    }
    assert!(model.right_seat().is_some_and(|right| {
        right.chrome.pending_delete.is_some()
            && right.delete_notice().is_some()
            && right.message().is_some()
    }));

    crate::ui::board::apply_intent(
        &mut domain,
        &mut model,
        crate::ui::input::BoardIntent::StageLeft,
        None,
    )
    .expect("leave preview rail");

    assert_eq!(model.wide_stage(), WideStage::Split);
    let right = model.right_seat().expect("retained preview seat");
    assert_eq!(right.active_project(), project.as_deref());
    assert_eq!(right.selected_id(), selected);
    assert_eq!(right.list_scroll(), 3);
    assert!(right.chrome.pending_delete.is_none());
    assert!(right.delete_notice().is_none());
    assert!(right.message().is_none());
}

#[test]
fn sync_from_domain_does_not_yank_home_tab_for_externally_created_tasks() {
    let mut domain = DomainState::new();
    let desk_task = create(&mut domain, "desk task", TaskScope::Global);

    let mut model = BoardModel::from_domain(&domain, Some(PathBuf::from(REPO_A)));
    model.board_location = BoardLocation::Desk;
    model.seed_selection();
    assert_eq!(model.nav_tab(), NavTab::Desk);

    // Another process adds a project task between two syncs.
    create(&mut domain, "external task", project(REPO_B));
    model.sync_from_domain(&domain);

    assert_eq!(
        model.nav_tab(),
        NavTab::Desk,
        "a background merge must not move the user's destination"
    );
    assert_eq!(model.selected_id(), Some(desk_task));
}

#[test]
fn sync_from_domain_surfaces_the_first_arriving_task_only_when_it_is_visible_here() {
    let domain = DomainState::new();
    let mut model = BoardModel::from_domain(&domain, Some(PathBuf::from(REPO_A)));
    model.board_location = BoardLocation::Desk;
    assert!(model.visible_ids().is_empty());

    // Another process captures a desk-visible task while this board shows nothing:
    // the desk's global lanes render it, so the pin moves to it.
    let mut domain = DomainState::new();
    let started = create(&mut domain, "first capture", TaskScope::Global);
    domain
        .set_status(started, HumanStatus::Started)
        .expect("start");
    model.sync_from_domain(&domain);

    assert_eq!(
        model.nav_tab(),
        NavTab::Desk,
        "surfacing never moves the destination"
    );
    assert_eq!(model.selected_id(), Some(started));

    // A task the current destination does not render never drags the view there.
    let mut model = BoardModel::from_domain(&domain, Some(PathBuf::from(REPO_A)));
    model.board_location = BoardLocation::Desk;
    model.selection_id = None;
    let mut domain = DomainState::new();
    create(&mut domain, "elsewhere", project(REPO_B));
    model.sync_from_domain(&domain);
    assert_eq!(model.nav_tab(), NavTab::Desk);
    assert_eq!(
        model.selected_id(),
        None,
        "an invisible arrival stays invisible rather than switching tabs"
    );
}

#[test]
fn pinned_quick_add_save_does_not_pin_invisible_row_under_project_focus() {
    let mut domain = DomainState::new();
    let in_a = create(&mut domain, "focus task", project(REPO_A));
    let in_b = create(&mut domain, "other task", project(REPO_B));

    let mut model = BoardModel::from_domain(&domain, Some(PathBuf::from(REPO_A)));
    model.board_location = BoardLocation::Project(PathBuf::from(REPO_A));
    model.selection_id = Some(in_a);

    // A quick-add draft saved with a !p token for another project: the saved task
    // exists but the focused lens does not render it.
    model.begin_quick_add_save(in_b, false);
    model.sync_from_domain(&domain);

    assert_eq!(
            model.selected_id(),
            Some(in_a),
            "under project focus a save outside the scope must not pin an invisible row,              and must keep instead of jumping to the first row"
        );
}

fn sample_cleanup_prompt(task_id: Uuid) -> CleanupPrompt {
    CleanupPrompt::single(CleanupRow {
        in_folder: false,
        task_id,
        number: 1,
        worktree: "/tmp/wt".to_string(),
        branch: "tsk/t1-demo".to_string(),
        base: "main".to_string(),
        dirty: false,
        dirty_files: Vec::new(),
        checked_out_elsewhere: false,
        branch_merged: true,
        workspace_exists: true,
        warning: None,
        base_available: true,
        merge_check: None,
        inspected: None,
        check_failed: false,
        unreachable_remote: None,
        pr: CleanupPr::default(),
    })
}

fn sample_dispatch_prompt() -> DispatchPrompt {
    DispatchPrompt::start_anyway(StartAnywayPrompt {
        waiting: vec!["T1 runs after T2 (started)".to_string()],
        intent: BoardIntent::SetStatus(HumanStatus::Started),
    })
}

#[test]
fn characterisation_cleanup_dispatch_launch_across_save_recovery() {
    let mut domain = DomainState::new();
    let id = create(&mut domain, "modal task", project(REPO_A));

    for resolution in [SaveResolution::Retried, SaveResolution::Cancelled] {
        // CleanupConfirm
        let mut model = BoardModel::from_domain(&domain, Some(PathBuf::from(REPO_A)));
        model.begin_cleanup_prompt(sample_cleanup_prompt(id));
        assert_eq!(model.input_mode(), BoardInputMode::CleanupConfirm);
        model.begin_save_recovery("disk full");
        assert_eq!(model.input_mode(), BoardInputMode::SaveRecovery);
        assert_eq!(model.popup(), BoardPopup::SaveRecovery);
        assert!(model.cleanup_prompt().is_some());
        model.end_save_recovery(resolution);
        // UiState keeps `modal` intact beneath `recovery` so closing recovery restores
        // both the painted card and its keyboard ownership (no orphan payload).
        assert_eq!(model.popup(), BoardPopup::CleanupConfirm);
        assert_eq!(model.input_mode(), BoardInputMode::CleanupConfirm);
        assert!(model.cleanup_prompt().is_some());

        // DispatchConfirm
        let mut model = BoardModel::from_domain(&domain, Some(PathBuf::from(REPO_A)));
        model.begin_dispatch_prompt(sample_dispatch_prompt());
        assert_eq!(model.input_mode(), BoardInputMode::DispatchConfirm);
        model.begin_save_recovery("disk full");
        assert_eq!(model.input_mode(), BoardInputMode::SaveRecovery);
        assert!(model.dispatch_prompt().is_some());
        model.end_save_recovery(resolution);
        assert_eq!(model.popup(), BoardPopup::DispatchConfirm);
        assert_eq!(model.input_mode(), BoardInputMode::DispatchConfirm);
        assert!(model.dispatch_prompt().is_some());

        // LaunchCard
        let mut model = BoardModel::from_domain(&domain, Some(PathBuf::from(REPO_A)));
        model.ui.modal = Some(ActiveModal::LaunchCard(
            super::super::launch_card::LaunchPrompt::new(PathBuf::from(REPO_A), None),
        ));
        assert_eq!(model.input_mode(), BoardInputMode::LaunchCard);
        model.begin_save_recovery("disk full");
        assert_eq!(model.input_mode(), BoardInputMode::SaveRecovery);
        assert!(model.launch_card().is_some());
        model.end_save_recovery(resolution);
        assert_eq!(model.popup(), BoardPopup::LaunchCard);
        assert_eq!(model.input_mode(), BoardInputMode::LaunchCard);
        assert!(model.launch_card().is_some());
    }

    // Proxy save recovery behaves identically to Retried on exit.
    let mut model = BoardModel::from_domain(&domain, Some(PathBuf::from(REPO_A)));
    model.begin_cleanup_prompt(sample_cleanup_prompt(id));
    model.begin_proxy_save_recovery("background failure");
    assert!(model.shows_save_recovery_proxy());
    assert_eq!(model.input_mode(), BoardInputMode::SaveRecovery);
    model.end_proxy_save_recovery();
    assert!(!model.shows_save_recovery_proxy());
    assert_eq!(model.popup(), BoardPopup::CleanupConfirm);
    assert_eq!(model.input_mode(), BoardInputMode::CleanupConfirm);
    assert!(model.cleanup_prompt().is_some());
}

#[test]
fn characterisation_project_picker_survives_save_recovery_and_proxy() {
    let mut domain = DomainState::new();
    create(&mut domain, "picker task", project(REPO_A));
    let mut model = BoardModel::from_domain(&domain, Some(PathBuf::from(REPO_A)));
    super::super::apply::apply_intent(
        &mut domain,
        &mut model,
        BoardIntent::OpenProjectSelector,
        None,
    )
    .expect("open project picker");
    assert_eq!(model.input_mode(), BoardInputMode::ProjectPicker);
    assert_eq!(model.popup(), BoardPopup::ProjectPicker);

    for proxy in [false, true] {
        if proxy {
            model.begin_proxy_save_recovery("bg failure");
        } else {
            model.begin_save_recovery("disk full");
        }
        assert_eq!(model.input_mode(), BoardInputMode::SaveRecovery);
        assert_eq!(model.popup(), BoardPopup::SaveRecovery);
        assert!(model.ui.project_picker().is_some());
        if proxy {
            model.end_proxy_save_recovery();
        } else {
            model.end_save_recovery(SaveResolution::Cancelled);
        }
        // UiState keeps `ProjectPicker` inside `modal` beneath `recovery`, so both
        // `input_mode()` and `popup()` restore ProjectPicker cleanly.
        assert_eq!(model.input_mode(), BoardInputMode::ProjectPicker);
        assert_eq!(model.popup(), BoardPopup::ProjectPicker);
        assert!(model.ui.project_picker().is_some());
    }
}

#[test]
fn characterisation_block_card_reraises_on_cancel_and_help_layering() {
    let mut domain = DomainState::new();
    let id = create(&mut domain, "blocked candidate", project(REPO_A));
    let mut model = BoardModel::from_domain(&domain, Some(PathBuf::from(REPO_A)));
    super::super::block::open_block_card(&mut model, vec![id]);
    assert_eq!(model.input_mode(), BoardInputMode::BlockCard);
    super::super::block::confirm_block_card(&mut domain, &mut model).expect("stage block");
    assert!(model
        .block_card()
        .is_some_and(super::super::block::BlockCard::is_pending));

    model.begin_save_recovery("disk full");
    assert_eq!(model.input_mode(), BoardInputMode::SaveRecovery);
    model.end_save_recovery(SaveResolution::Cancelled);
    assert_eq!(model.input_mode(), BoardInputMode::BlockCard);
    assert_eq!(model.popup(), BoardPopup::BlockCard);
    assert!(model.block_card().is_some());
    assert!(!model.block_card().unwrap().is_pending());

    // Help over SaveRecovery closes nothing and returns to SaveRecovery.
    model.begin_save_recovery("disk full");
    super::super::apply::apply_intent(&mut domain, &mut model, BoardIntent::OpenHelp, None)
        .expect("open help over recovery");
    assert_eq!(model.input_mode(), BoardInputMode::Help);
    assert_eq!(model.popup(), BoardPopup::SaveRecovery);
    super::super::apply::apply_intent(&mut domain, &mut model, BoardIntent::CloseHelp, None)
        .expect("close help over recovery");
    assert_eq!(model.input_mode(), BoardInputMode::SaveRecovery);
    model.end_save_recovery(SaveResolution::Retried);

    // Help over ProjectPicker and LaunchCard preserves the card underneath.
    let mut picker_model = BoardModel::from_domain(&domain, Some(PathBuf::from(REPO_A)));
    super::super::apply::apply_intent(
        &mut domain,
        &mut picker_model,
        BoardIntent::OpenProjectSelector,
        None,
    )
    .expect("open picker");
    super::super::apply::apply_intent(&mut domain, &mut picker_model, BoardIntent::OpenHelp, None)
        .expect("open help over picker");
    assert_eq!(picker_model.input_mode(), BoardInputMode::Help);
    assert_eq!(picker_model.popup(), BoardPopup::ProjectPicker);
    super::super::apply::apply_intent(&mut domain, &mut picker_model, BoardIntent::CloseHelp, None)
        .expect("close help over picker");
    assert_eq!(picker_model.input_mode(), BoardInputMode::ProjectPicker);

    let mut launch_model = BoardModel::from_domain(&domain, Some(PathBuf::from(REPO_A)));
    launch_model.ui.modal = Some(ActiveModal::LaunchCard(
        super::super::launch_card::LaunchPrompt::new(PathBuf::from(REPO_A), None),
    ));
    super::super::apply::apply_intent(&mut domain, &mut launch_model, BoardIntent::OpenHelp, None)
        .expect("open help over launch");
    assert_eq!(launch_model.input_mode(), BoardInputMode::Help);
    assert_eq!(launch_model.popup(), BoardPopup::LaunchCard);
    launch_model.close_help();
    assert_eq!(launch_model.input_mode(), BoardInputMode::LaunchCard);

    // Help over CleanupConfirm closes the cleanup card.
    let mut cleanup_model = BoardModel::from_domain(&domain, Some(PathBuf::from(REPO_A)));
    cleanup_model.begin_cleanup_prompt(sample_cleanup_prompt(id));
    super::super::apply::apply_intent(&mut domain, &mut cleanup_model, BoardIntent::OpenHelp, None)
        .expect("open help over cleanup");
    assert_eq!(cleanup_model.input_mode(), BoardInputMode::Help);
    assert_eq!(cleanup_model.popup(), BoardPopup::None);
    assert!(cleanup_model.cleanup_prompt().is_none());
}

#[test]
fn characterisation_has_unsaved_work_under_help_search_and_list_picker() {
    let mut domain = DomainState::new();
    let id = create(&mut domain, "clean page task", project(REPO_A));
    let mut model = BoardModel::from_domain(&domain, Some(PathBuf::from(REPO_A)));
    model.selection_id = Some(id);
    super::super::apply::apply_intent(&mut domain, &mut model, BoardIntent::OpenTaskPage, None)
        .expect("open clean task page");
    assert_eq!(model.input_mode(), BoardInputMode::TaskPage);
    assert!(!model.has_unsaved_work());

    // Help directly over clean TaskPage reads clean.
    super::super::apply::apply_intent(&mut domain, &mut model, BoardIntent::OpenHelp, None)
        .expect("open help");
    assert!(!model.has_unsaved_work());
    model.close_help();

    // Search directly over clean TaskPage reads clean.
    super::super::apply::apply_intent(&mut domain, &mut model, BoardIntent::FocusSearch, None)
        .expect("focus search");
    assert!(!model.has_unsaved_work());

    // Help over Search over clean TaskPage unwraps only once (legacy reads Search -> unsaved).
    super::super::apply::apply_intent(&mut domain, &mut model, BoardIntent::OpenHelp, None)
        .expect("open help over search");
    assert!(model.has_unsaved_work());
    model.close_help();
    super::super::apply::apply_intent(&mut domain, &mut model, BoardIntent::PinSearch, None)
        .expect("pin search");
    assert!(!model.has_unsaved_work());

    // ListPicker over clean TaskPage reads as unsaved.
    model.open_assignee_picker(vec![id], None);
    assert_eq!(model.input_mode(), BoardInputMode::ListPicker);
    assert!(model.has_unsaved_work());
}

#[test]
fn begin_save_recovery_preserves_proxy_flag() {
    let mut model = BoardModel::from_tasks(Vec::new(), None);
    model.begin_proxy_save_recovery("background failure");
    assert!(model.shows_save_recovery_proxy());
    assert!(!model.owns_save_recovery());

    model.begin_save_recovery("second failure while proxy is up");
    assert!(
        model.shows_save_recovery_proxy(),
        "re-entering begin_save_recovery must not turn a proxy recovery into an owner"
    );
    assert!(!model.owns_save_recovery());
}

/// Opening a task page, the project picker and each filter picker asks the disk about each
/// project path a fixed number of times, never once per task.
#[test]
fn the_pickers_look_each_project_path_up_once() {
    static SEQ: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);
    let root = std::env::temp_dir().join(format!(
        "tsk-picker-lookups-{}-{}",
        std::process::id(),
        SEQ.fetch_add(1, std::sync::atomic::Ordering::Relaxed)
    ));
    let projects: Vec<String> = ["live-a", "live-b", "filed-a", "filed-b"]
        .iter()
        .map(|name| {
            let path = root.join(name);
            std::fs::create_dir_all(&path).expect("project directory");
            path.to_string_lossy().into_owned()
        })
        .collect();
    let mut domain = DomainState::new();
    for index in 0..120 {
        let path = projects[index % projects.len()].clone();
        domain
            .create(
                format!("task {index}"),
                None,
                TaskScope::Project { path },
                ProvenanceOrigin::Manual,
                None,
            )
            .expect("create");
    }
    for filed in &projects[2..] {
        domain.archive_project(filed).expect("archive");
    }
    let lookups = |what: &str, open: &mut dyn FnMut()| {
        let before = crate::scope::disk_lookups();
        open();
        let asked = crate::scope::disk_lookups() - before;
        assert!(asked <= 24, "{what}: {asked} lookups for 120 tasks");
    };

    let mut model = BoardModel::from_domain(&domain, Some(PathBuf::from(&projects[0])));
    lookups("project options", &mut || {
        assert_eq!(
            model.project_options().len(),
            3,
            "home and two live projects"
        );
    });
    lookups("desk filter", &mut || {
        model.open_desk_filter_picker(FilterTab::Projects)
    });
    model.board_location = BoardLocation::Projects;
    lookups("projects view", &mut || model.open_projects_view_picker());
    model.board_location = BoardLocation::Project(PathBuf::from(&projects[0]));
    lookups("project filter", &mut || model.open_thread_filter_picker());
    // The highlight on the last of many projects: each path once, not once per row above it.
    let many: Vec<PathBuf> = (0..30).map(|n| root.join(format!("many-{n}"))).collect();
    let mut crowded = DomainState::new();
    for path in &many {
        std::fs::create_dir_all(path).expect("project directory");
        let scope = TaskScope::Project {
            path: path.to_string_lossy().into_owned(),
        };
        crowded
            .create("task", None, scope, ProvenanceOrigin::Manual, None)
            .expect("create");
    }
    let mut picker = BoardModel::from_domain(&crowded, None);
    crate::ui::board::apply_intent(
        &mut crowded,
        &mut picker,
        BoardIntent::OpenProjectSelector,
        None,
    )
    .expect("picker");
    let last = picker.project_options().len() - 1;
    picker.ui.project_picker_mut().expect("picker").selected = last;
    let before = crate::scope::disk_lookups();
    picker.refresh_project_picker();
    let asked = crate::scope::disk_lookups() - before;
    assert!(asked <= 3 * many.len(), "{asked} lookups for 30 projects");
    assert_eq!(picker.ui.project_picker().expect("picker").selected, last);

    let task = domain.tasks()[0].clone();
    lookups("task page", &mut || {
        let form = BoardForm::task(
            &task,
            None,
            domain.tasks(),
            CaptureField::Title,
            &domain.archived_projects(),
            &[],
        );
        assert_eq!(
            form.scope_options.len(),
            3,
            "two live projects and the desk"
        );
    });
    let _ = std::fs::remove_dir_all(root);
}

/// A task's page mid-edit, beside two other tasks, its board and its domain.
fn page_mid_edit() -> (DomainState, BoardModel, Uuid) {
    let mut domain = DomainState::new();
    let ids: Vec<Uuid> = ["the page", "second", "third"]
        .iter()
        .map(|title| {
            domain
                .create(
                    *title,
                    None,
                    TaskScope::Project {
                        path: "/w/first".into(),
                    },
                    ProvenanceOrigin::Manual,
                    None,
                )
                .expect("create")
        })
        .collect();
    domain.assign_numbers_for_persistence();
    let mut model = BoardModel::from_domain(&domain, Some(PathBuf::from("/w/first")));
    model.agent_names = vec!["builder".into(), "reviewer".into()];
    assert!(model.select_row(ids[0]), "the task is listed");
    for intent in [BoardIntent::OpenTaskPage, BoardIntent::BeginEditTitle] {
        crate::ui::board::apply_intent(&mut domain, &mut model, intent, None).expect("edit");
    }
    assert_eq!(
        model.form.as_ref().and_then(BoardForm::task_id),
        Some(ids[0])
    );
    (domain, model, ids[0])
}

/// Every field picked or typed in one line is guarded like title and notes: changed on both
/// sides it is refused by name, with their value stored and yours in the draft.
#[test]
fn every_field_changed_on_both_sides_is_refused_by_name() {
    use crate::domain::{Assignee, TaskEdit};
    use crate::ui::edit::seeded_draft;
    type Mine = fn(&mut BoardForm);
    let project = |path: &str| TaskScope::Project { path: path.into() };
    let fields: Vec<(&str, CaptureField, Mine, TaskEdit)> = vec![
        (
            "project",
            CaptureField::Scope,
            |form| form.scope = TaskScope::Global,
            TaskEdit {
                scope: Some(project("/w/theirs")),
                ..TaskEdit::default()
            },
        ),
        (
            "thread",
            CaptureField::Thread,
            |form| form.thread = seeded_draft("mine"),
            TaskEdit {
                thread: Some(Some("theirs".into())),
                ..TaskEdit::default()
            },
        ),
        (
            "assignee",
            CaptureField::Assignee,
            |form| form.assignee = Some(Assignee::person("me")),
            TaskEdit {
                assignee: Some(Some(Assignee::person("them"))),
                ..TaskEdit::default()
            },
        ),
        (
            "base",
            CaptureField::Base,
            |form| form.base = Some("mine".into()),
            TaskEdit {
                base: Some(Some("theirs".into())),
                ..TaskEdit::default()
            },
        ),
        (
            "due",
            CaptureField::Due,
            |form| form.due = seeded_draft("2026-12-01"),
            TaskEdit {
                due: Some(Some("2026-11-30".into())),
                ..TaskEdit::default()
            },
        ),
        (
            "after",
            CaptureField::After,
            |form| form.after = vec![2],
            TaskEdit {
                after: Some(vec![3]),
                ..TaskEdit::default()
            },
        ),
    ];
    for (name, field, mine, theirs) in fields {
        for noticed in [false, true] {
            let (mut domain, mut model, id) = page_mid_edit();
            mine(model.form.as_mut().expect("form"));
            domain.edit_task(id, &theirs).expect("their edit");
            if noticed {
                model.sync_from_domain(&domain);
            }
            let stored = domain.get(id).expect("task").clone();
            let outcome = crate::ui::board::apply_intent(
                &mut domain,
                &mut model,
                BoardIntent::ConfirmEdit,
                None,
            );
            assert_eq!(outcome, Ok(crate::ui::board::IntentOutcome::None), "{name}");
            let message = model.message().unwrap_or_default().to_string();
            assert!(
                message.starts_with(&format!("{name} changed elsewhere")),
                "{name}, noticed: {noticed}: {message}"
            );
            assert_eq!(
                domain.get(id).expect("task"),
                &stored,
                "{name}: theirs stays"
            );
            let form = model.form.as_ref().expect("form");
            assert!(
                form.field_differs(field, &stored),
                "{name}: the draft stays"
            );
        }
    }
}

/// An open list keeps its highlight when another writer changes the field under it, so Enter
/// picks the row that was highlighted.
#[test]
fn an_open_dropdown_keeps_its_highlight_when_the_field_changes_elsewhere() {
    use crate::domain::{Assignee, TaskEdit};
    let theirs = [
        (
            CaptureField::Assignee,
            TaskEdit {
                assignee: Some(Some(Assignee::agent("reviewer"))),
                ..TaskEdit::default()
            },
        ),
        (
            CaptureField::Scope,
            TaskEdit {
                scope: Some(TaskScope::Project {
                    path: "/w/theirs".into(),
                }),
                ..TaskEdit::default()
            },
        ),
    ];
    for (field, theirs) in theirs {
        let (mut domain, mut model, id) = page_mid_edit();
        let apply = |domain: &mut DomainState, model: &mut BoardModel, intent| {
            crate::ui::board::apply_intent(domain, model, intent, None).expect("intent");
        };
        apply(
            &mut domain,
            &mut model,
            BoardIntent::OpenFormDropdown(field),
        );
        apply(&mut domain, &mut model, BoardIntent::FormDropdownNext);
        let highlighted = |model: &BoardModel| {
            let form = model.form.as_ref().expect("form");
            (form.assignee_selected, form.scope_selected)
        };
        let before = highlighted(&model);
        let form = model.form.as_ref().expect("form");
        let (assignee, scope) = (
            form.assignee_options[before.0].clone(),
            form.scope_options[before.1].clone(),
        );
        domain.edit_task(id, &theirs).expect("their edit");
        model.sync_from_domain(&domain);
        assert_eq!(highlighted(&model), before, "{field:?}");
        apply(&mut domain, &mut model, BoardIntent::ConfirmFormDropdown);
        let form = model.form.as_ref().expect("form");
        match field {
            CaptureField::Assignee => assert_eq!(form.assignee, assignee),
            _ => assert_eq!(form.scope, scope),
        }
    }
}

/// Every sync refreshes an open filter picker, so only a snapshot that came another way can be
/// behind it. A filter on a machine that is gone would have no tab to take it off with.
#[test]
fn a_filter_the_board_no_longer_has_is_not_applied() {
    use crate::domain::EnvId;
    let vps = EnvId::parse("vps-1").expect("id");
    let mut state = DomainState::new();
    let app = TaskScope::Project {
        path: "/w/app".into(),
    };
    let origin = ProvenanceOrigin::Manual;
    let task = state.create("work", None, app, origin, None);
    task.expect("task");
    let without = state.clone();
    state.register_environment(&vps, "vps").expect("env");
    for on_desk in [true, false] {
        let mut model = BoardModel::from_domain(&state, None);
        if on_desk {
            model.open_desk_filter_picker(FilterTab::Environments);
        } else {
            model.set_selected_project(Some(PathBuf::from("/w/app")));
            model.open_thread_filter_picker();
            assert!(model.switch_list_picker_tab(Some(FilterTab::Environments), true));
        }
        assert!(model.select_list_picker_option(2));
        let (_, option) = model.selected_list_picker_option().expect("option");
        assert_eq!(option.value, ListPickerValue::EnvFilterOn(vps.clone()));
        model.snapshot = Arc::new(BoardSnapshot::from_domain(&without));
        assert_eq!(model.confirm_list_picker(), None);
        assert_eq!(model.viewed, EnvFilter::All);
        assert_eq!(model.list_picker_tab(), Some(FilterTab::Threads));
    }
}

/// Many projects, each under two spellings: they are one row a project, found without comparing
/// every pair, and a tab that lists no project looks at none.
#[cfg(unix)]
#[test]
fn the_desk_filter_groups_the_spellings_of_a_project_without_comparing_every_pair() {
    use crate::domain::EnvId;
    const PROJECTS: usize = 30;
    let root = std::env::temp_dir().join(format!("tsk-desk-filter-{}", Uuid::new_v4()));
    let mut state = DomainState::new();
    let vps = EnvId::parse("vps-1").expect("id");
    state.register_environment(&vps, "vps").expect("env");
    let add = |state: &mut DomainState, path: String| {
        let origin = ProvenanceOrigin::Manual;
        let scope = TaskScope::Project { path };
        let task = state.create("work", None, scope, origin, None);
        task.expect("task");
    };
    let mut real = Vec::new();
    for number in 0..PROJECTS {
        let [path, link] = ["app", "link"].map(|kind| root.join(format!("{kind}-{number:02}")));
        std::fs::create_dir_all(&path).expect("project");
        std::os::unix::fs::symlink(&path, &link).expect("link");
        let [path, link] = [path, link].map(|path| path.to_string_lossy().into_owned());
        add(&mut state, path.clone());
        add(&mut state, link);
        real.push(path);
    }
    // The first one's path on another machine is another project.
    let there = format!("tsk-env://vps-1{}", real[0]);
    add(&mut state, there.clone());
    let mut model = BoardModel::from_domain(&state, None);
    let measured = |model: &mut BoardModel, act: &dyn Fn(&mut BoardModel)| {
        use crate::scope::{disk_lookups, path_comparisons};
        let before = (disk_lookups(), path_comparisons());
        act(model);
        (disk_lookups() - before.0, path_comparisons() - before.1)
    };

    let open = |model: &mut BoardModel| model.open_desk_filter_picker(FilterTab::Projects);
    let (asked, compared) = measured(&mut model, &open);
    assert!(asked <= 2 * PROJECTS, "{asked} lookups");
    assert_eq!(compared, 0, "no filter to find, no pair to compare");
    let listed = |model: &BoardModel| -> Vec<(String, usize)> {
        let options = model.visible_list_picker_options().into_iter();
        let project = |(_, option): (usize, ListPickerOption)| match option.value {
            ListPickerValue::DeskProject(path) => Some((path, option.count.expect("count"))),
            _ => None,
        };
        options.filter_map(project).collect()
    };
    let mut expected: Vec<(String, usize)> = real.iter().map(|path| (path.clone(), 2)).collect();
    expected.insert(1, (there, 1));
    assert_eq!(listed(&model), expected, "under the first spelling");

    // The choice in force and the cursor are each looked for once, not in every pair.
    model.desk_filter.project = ProjectFilter::Named(real[7].replace("app-", "link-"));
    let refresh = |model: &mut BoardModel| model.refresh_filter_picker();
    let (asked, compared) = measured(&mut model, &refresh);
    assert!(asked <= 4 * PROJECTS + 4, "{asked} lookups");
    assert!(compared <= 2 * PROJECTS + 4, "{compared} comparisons");
    let active = model.list_picker_active().expect("active");
    let (_, option) = &model.visible_list_picker_options()[active];
    assert_eq!(option.value, ListPickerValue::DeskProject(real[7].clone()));

    // On a tab without projects none is looked at, also when its choice is checked again.
    model.open_desk_filter_picker(FilterTab::Environments);
    assert!(model.select_list_picker_option(2));
    let confirm = |model: &mut BoardModel| {
        let chosen = ListPickerValue::EnvFilterOn(EnvId::parse("vps-1").expect("id"));
        assert_eq!(model.confirm_list_picker(), Some(chosen));
    };
    for tab in [FilterTab::Threads, FilterTab::Assignees] {
        let open = |model: &mut BoardModel| {
            let mut other = model.clone();
            other.open_desk_filter_picker(tab);
            other.refresh_filter_picker();
        };
        assert_eq!(measured(&mut model, &open), (0, 0), "{tab:?}");
    }
    assert_eq!(measured(&mut model, &refresh), (0, 0));
    assert_eq!(measured(&mut model, &confirm), (0, 0));
    assert_eq!(model.viewed, EnvFilter::Env(vps));
    std::fs::remove_dir_all(&root).expect("clean up");
}

fn board_of(slot: Uuid) -> BoardModel {
    let mut model = BoardModel::from_domain(&DomainState::new(), None);
    model.homes.shown = slot;
    model
}

/// What a board says of itself is still of its own Home once another board says it, also in the project beside
/// the list.
#[test]
fn a_message_that_went_on_is_forgotten_with_the_home_it_is_of() {
    let (own, other) = (Uuid::from_u128(1), Uuid::from_u128(2));
    for closed in [own, other] {
        let (mut here, mut there) = (board_of(own), board_of(other));
        here.right_seat = Some(Box::new(board_of(own)));
        there.set_message("canary");
        let said = there.take_said();
        here.say_too(said.clone());
        let right = here.right_seat.as_deref_mut().expect("the project");
        right.say_too(said);
        here.forget_home(closed);
        let left = (closed == own).then_some("canary");
        assert_eq!(here.message(), left);
        assert_eq!(here.right_seat().and_then(BoardModel::message), left);
    }
}

/// What waits under a shorter message is of its own Home too: as that goes on to another board, as the shorter
/// one's time is up, and as the shorter one is forgotten.
#[test]
fn what_a_message_covers_is_forgotten_with_the_home_it_is_of() {
    let [own, other, third] = [1, 2, 3].map(Uuid::from_u128);
    let hour = Some(std::time::Duration::from_secs(3600));
    let carried = || {
        let (mut here, mut there) = (board_of(own), board_of(other));
        there.set_message("canary");
        there.say_of(other, "short", hour);
        here.say_too(there.take_said());
        here
    };
    let covered = |by: Uuid| {
        let mut here = board_of(own);
        here.say_of(other, "canary", None);
        here.say_of(by, "short", hour);
        here
    };
    for (closed, left) in [(own, Some("canary")), (other, None)] {
        for (at, mut here) in [carried(), covered(own)].into_iter().enumerate() {
            if at == 1 && closed == own {
                continue;
            }
            here.forget_home(closed);
            here.end_message_ttl();
            here.expire_ephemeral_message();
            assert_eq!(here.message(), left, "{at}");
        }
        // The other way round: it is up by itself first.
        let mut here = carried();
        here.end_message_ttl();
        here.expire_ephemeral_message();
        assert_eq!(here.message(), Some("canary"));
        here.forget_home(closed);
        assert_eq!(here.message(), left);
        // What covered it went with its own Home before.
        let mut here = covered(third);
        here.forget_home(third);
        assert_eq!(here.message(), Some("canary"));
        here.forget_home(closed);
        assert_eq!(here.message(), left);
    }
}

/// A notice of another Home waits behind a save that failed here. That Home closes meanwhile: the save goes
/// through, and nothing brings the notice back.
#[test]
fn a_notice_that_waits_is_forgotten_with_its_home() {
    let (own, other) = (Uuid::from_u128(1), Uuid::from_u128(2));
    for closed in [own, other] {
        let (mut here, mut there) = (board_of(own), board_of(other));
        there.arm_delete_notice(Some("T1"), "canary");
        here.say_too(there.take_said());
        here.begin_save_recovery("no room");
        assert_eq!(here.delete_notice(), None);
        here.forget_home(closed);
        here.end_save_recovery(SaveResolution::Retried);
        let is_gone = here.delete_notice().is_none();
        assert_eq!(is_gone, closed == other);
    }
}

/// Only the notice of that Home goes, wherever it is on the board. What else was said stays.
#[test]
fn a_notice_goes_alone_wherever_it_is() {
    let (own, other) = (Uuid::from_u128(1), Uuid::from_u128(2));
    for of in [own, other] {
        for gone in [own, other] {
            let notice = || {
                let mut there = board_of(of);
                there.arm_delete_notice(Some("T1"), "canary");
                there.take_said()
            };
            let mut here = board_of(own);
            here.say_too(notice());
            here.set_message("undone");
            let mut right = board_of(own);
            right.say_too(notice());
            here.right_seat = Some(Box::new(right));
            here.clear_delete_notice_for(gone);
            assert_eq!(here.delete_notice().is_none(), of == gone);
            let right = here.right_seat().expect("the project");
            assert_eq!(right.delete_notice().is_none(), of == gone);
            assert_eq!(here.message(), Some("undone"));

            // It waits behind a save that failed.
            let mut here = board_of(own);
            here.say_too(notice());
            here.begin_save_recovery("no room");
            here.clear_delete_notice_for(gone);
            assert!(here.message().is_some_and(|said| said.contains("no room")));
            here.end_save_recovery(SaveResolution::Retried);
            assert_eq!(here.delete_notice().is_none(), of == gone);
        }
    }
}

/// The list of all Homes never goes back to one project, which is of one Home.
#[test]
fn how_the_list_is_looked_at_is_never_one_project() {
    let project = || "/w/app".into();
    for (at, is) in [
        (BoardLocation::Project(project()), BoardLocation::Desk),
        (
            BoardLocation::ArchivedProject(project()),
            BoardLocation::Desk,
        ),
        (BoardLocation::Projects, BoardLocation::Projects),
        (BoardLocation::Desk, BoardLocation::Desk),
    ] {
        let mut on_all = board_of(Uuid::from_u128(1)).on_all();
        on_all.board_location = at;
        let lens = on_all.lens().on_the_list();
        on_all.look_through(&lens);
        assert!(!on_all.is_past_all());
        assert_eq!(on_all.board_location, is);
    }
}
