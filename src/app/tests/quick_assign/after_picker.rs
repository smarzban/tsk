use super::*;

#[test]
fn a_done_on_the_board_starts_the_ready_task_it_released_and_undo_reverts_both() {
    let temp = Temp::new("after-done", &["builder"]);
    let (mut domain, mut model, ids) = board(&temp, &["first", "second", "third"]);
    let mut host = fake_host(&temp);
    link(
        &temp,
        &mut domain,
        &mut model,
        ids[1],
        &[ids[0]],
        HumanStatus::Ready,
    );
    link(
        &temp,
        &mut domain,
        &mut model,
        ids[2],
        &[ids[0]],
        HumanStatus::Open,
    );
    let (first, second) = (number_of(&domain, ids[0]), number_of(&domain, ids[1]));
    select(&mut domain, &mut model, ids[0]);
    handle(
        &temp,
        &mut domain,
        &mut model,
        BoardIntent::Complete,
        &mut host,
    );
    let disk = temp.store.load().expect("load");
    assert_eq!(status_of(&disk, ids[0]), HumanStatus::Done);
    assert_eq!(status_of(&disk, ids[1]), HumanStatus::Started, "same save");
    assert_eq!(
        status_of(&disk, ids[2]),
        HumanStatus::Open,
        "open does not move"
    );
    assert_eq!(
        model.message(),
        Some(format!("T{second} started · T{first} done").as_str())
    );
    let trail = crate::activity::paper_trail(disk.get(ids[1]).expect("task"));
    assert_eq!(trail[0].text, format!("started · after T{first}"));
    assert_eq!(host.ran, 0, "unassigned: no launch");

    handle(&temp, &mut domain, &mut model, BoardIntent::Undo, &mut host);
    let disk = temp.store.load().expect("load");
    assert_eq!(status_of(&disk, ids[0]), HumanStatus::Open);
    assert_eq!(status_of(&disk, ids[1]), HumanStatus::Ready);
    assert_eq!(
        model.message(),
        Some(format!("done undone · T{first} back to open · T{second} back to ready").as_str())
    );
}

#[test]
fn a_done_dispatches_an_assigned_released_task_and_undo_keeps_its_agent() {
    let temp = Temp::new("after-dispatch", &["builder"]);
    let (mut domain, mut model, ids) = board(&temp, &["first", "second"]);
    let mut host = fake_host(&temp);
    domain
        .assign(ids[1], Some("builder".into()))
        .expect("assign");
    temp.store.reload_merge_save(&mut domain).expect("save");
    link(
        &temp,
        &mut domain,
        &mut model,
        ids[1],
        &[ids[0]],
        HumanStatus::Ready,
    );
    let (first, second) = (number_of(&domain, ids[0]), number_of(&domain, ids[1]));
    select(&mut domain, &mut model, ids[0]);
    handle(
        &temp,
        &mut domain,
        &mut model,
        BoardIntent::Complete,
        &mut host,
    );
    assert_eq!(host.ran, 1, "the released task's agent launched");
    let disk = temp.store.load().expect("load");
    let task = disk.get(ids[1]).expect("task");
    assert_eq!(task.status, HumanStatus::Started);
    assert!(
        task.dispatch.is_some(),
        "dispatch recorded right after the done"
    );
    assert_no_launch_noted(&temp);
    assert_eq!(
        model.message(),
        Some(format!("T{second} dispatched to @builder · T{first} done").as_str())
    );
    handle(&temp, &mut domain, &mut model, BoardIntent::Undo, &mut host);
    let disk = temp.store.load().expect("load");
    assert_eq!(status_of(&disk, ids[1]), HumanStatus::Ready);
    assert!(disk.get(ids[1]).expect("task").dispatch.is_some());
    assert_eq!(
        model.message(),
        Some(
            format!(
                "done undone · T{first} back to open · T{second} back to ready · @builder kept running"
            )
            .as_str()
        )
    );
}

#[test]
fn a_failed_released_launch_keeps_the_task_ready_and_the_done() {
    let temp = Temp::new("after-failed", &["builder"]);
    let (mut domain, mut model, ids) = board(&temp, &["first", "second"]);
    let mut host = fake_host(&temp);
    host.fail_launch = Some("herdr refused".into());
    domain
        .assign(ids[1], Some("builder".into()))
        .expect("assign");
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
    handle(
        &temp,
        &mut domain,
        &mut model,
        BoardIntent::Complete,
        &mut host,
    );
    let disk = temp.store.load().expect("load");
    assert_eq!(status_of(&disk, ids[0]), HumanStatus::Done);
    assert_eq!(status_of(&disk, ids[1]), HumanStatus::Ready);
    assert!(
        model
            .message()
            .is_some_and(|message| message.starts_with(&format!("T{second} back to ready: "))),
        "{:?}",
        model.message()
    );
}

/// Another writer completed one prerequisite after the board last read the store: the
/// release is decided against the merged state, so the board's done of the other one still
/// starts the waiting task.
#[test]
fn a_done_releases_against_a_prerequisite_another_writer_completed() {
    let temp = Temp::new("after-merged", &["builder"]);
    let (mut domain, mut model, ids) = board(&temp, &["first", "second", "third"]);
    let mut host = fake_host(&temp);
    link(
        &temp,
        &mut domain,
        &mut model,
        ids[2],
        &[ids[0], ids[1]],
        HumanStatus::Ready,
    );
    let mut other = temp.store.load().expect("load");
    other
        .set_status(ids[1], HumanStatus::Done)
        .expect("done elsewhere");
    temp.store
        .reload_merge_save(&mut other)
        .expect("save elsewhere");
    assert_eq!(
        status_of(&domain, ids[1]),
        HumanStatus::Open,
        "the board has not read it"
    );

    let (first, third) = (number_of(&domain, ids[0]), number_of(&domain, ids[2]));
    select(&mut domain, &mut model, ids[0]);
    handle(
        &temp,
        &mut domain,
        &mut model,
        BoardIntent::Complete,
        &mut host,
    );
    let disk = temp.store.load().expect("load");
    assert_eq!(status_of(&disk, ids[1]), HumanStatus::Done);
    assert_eq!(status_of(&disk, ids[2]), HumanStatus::Started);
    assert_eq!(
        model.message(),
        Some(format!("T{third} started · T{first} done").as_str())
    );
}

/// While a marked-set dispatch is still landing (it may be launching this very task), a
/// released assigned task stays ready and says how to start it.
#[test]
fn a_released_task_never_launches_while_a_bulk_dispatch_runs() {
    let temp = Temp::new("after-bulk-running", &["builder"]);
    let (mut domain, mut model, ids) = board(&temp, &["first", "second"]);
    let mut host = fake_host(&temp);
    domain
        .assign(ids[1], Some("builder".into()))
        .expect("assign");
    temp.store.reload_merge_save(&mut domain).expect("save");
    link(
        &temp,
        &mut domain,
        &mut model,
        ids[1],
        &[ids[0]],
        HumanStatus::Ready,
    );
    model.begin_bulk_dispatch(crate::ui::board::BulkDispatchRun::new(
        dispatch::LaunchBatch::new(1),
        1,
    ));
    let (first, second) = (number_of(&domain, ids[0]), number_of(&domain, ids[1]));
    select(&mut domain, &mut model, ids[0]);
    handle(
        &temp,
        &mut domain,
        &mut model,
        BoardIntent::Complete,
        &mut host,
    );
    assert_eq!(host.ran, 0, "no second launch beside the running batch");
    let disk = temp.store.load().expect("load");
    let task = disk.get(ids[1]).expect("task");
    assert_eq!(task.status, HumanStatus::Ready, "it waits for a start");
    assert!(task.dispatch.is_none());
    assert_eq!(
        model.message(),
        Some(
            format!("T{second} waits: a dispatch is running; ctrl+s starts it · T{first} done")
                .as_str()
        )
    );
}

/// Two marked prerequisites of one assigned ready task, completed together: one launch, one
/// released row, and one undo puts all three back.
#[test]
fn a_marked_done_of_two_prerequisites_launches_their_dependent_once() {
    let temp = Temp::new("after-marked-done", &["builder"]);
    let (mut domain, mut model, ids) = board(&temp, &["first", "second", "third"]);
    let mut host = fake_host(&temp);
    domain
        .assign(ids[2], Some("builder".into()))
        .expect("assign");
    temp.store.reload_merge_save(&mut domain).expect("save");
    link(
        &temp,
        &mut domain,
        &mut model,
        ids[2],
        &[ids[0], ids[1]],
        HumanStatus::Ready,
    );
    apply_intent(&mut domain, &mut model, BoardIntent::ToggleMarkMode, None).expect("marks");
    for id in [ids[0], ids[1]] {
        select(&mut domain, &mut model, id);
        apply_intent(&mut domain, &mut model, BoardIntent::MarkToggle, None).expect("mark");
    }
    let (first, second, third) = (
        number_of(&domain, ids[0]),
        number_of(&domain, ids[1]),
        number_of(&domain, ids[2]),
    );
    let saves = temp.store.durable_saves();
    let undo = temp.store.load().expect("load").undo_len();
    handle(
        &temp,
        &mut domain,
        &mut model,
        BoardIntent::Complete,
        &mut host,
    );
    assert_eq!(host.ran, 1, "one launch for the shared dependent");
    assert_eq!(
        temp.store.durable_saves() - saves,
        2,
        "the dones and the start, then the dispatch record"
    );
    let first_save = &host.disk_at_launch[0];
    assert_eq!(status_of(first_save, ids[0]), HumanStatus::Done);
    assert_eq!(status_of(first_save, ids[1]), HumanStatus::Done);
    assert_eq!(status_of(first_save, ids[2]), HumanStatus::Started);
    assert!(first_save.get(ids[2]).expect("task").dispatch.is_none());
    let disk = temp.store.load().expect("load");
    assert!(disk.get(ids[2]).expect("task").dispatch.is_some());
    assert_eq!(disk.undo_len(), undo + 1, "one undo entry");
    assert_eq!(status_of(&disk, ids[0]), HumanStatus::Done);
    assert_eq!(status_of(&disk, ids[1]), HumanStatus::Done);
    assert_eq!(status_of(&disk, ids[2]), HumanStatus::Started);
    let message = model.message().expect("message").to_string();
    assert_eq!(
        message.matches(&format!("T{third} dispatched")).count(),
        1,
        "{message}"
    );
    assert!(
        message.ends_with(&format!("T{second} done"))
            || message.ends_with(&format!("T{first} done")),
        "{message}"
    );

    handle(&temp, &mut domain, &mut model, BoardIntent::Undo, &mut host);
    let disk = temp.store.load().expect("load");
    assert_eq!(status_of(&disk, ids[0]), HumanStatus::Open);
    assert_eq!(status_of(&disk, ids[1]), HumanStatus::Open);
    assert_eq!(status_of(&disk, ids[2]), HumanStatus::Ready);
    assert_eq!(host.ran, 1, "undo launches nothing");
}

/// The done's first save fails after the merge decided the release: Retry decides again and
/// launches the assigned dependent exactly once; Cancel drops the done and launches nothing.
#[test]
fn a_failed_first_save_retries_the_release_and_launches_once() {
    for retry in [true, false] {
        let temp = Temp::new("after-first-save", &["builder"]);
        let (mut domain, mut model, ids) = board(&temp, &["first", "second"]);
        let mut host = fake_host(&temp);
        domain
            .assign(ids[1], Some("builder".into()))
            .expect("assign");
        temp.store.reload_merge_save(&mut domain).expect("save");
        link(
            &temp,
            &mut domain,
            &mut model,
            ids[1],
            &[ids[0]],
            HumanStatus::Ready,
        );
        select(&mut domain, &mut model, ids[0]);
        let mut recovery = SaveRecovery::new();
        let step = |domain: &mut DomainState,
                    model: &mut BoardModel,
                    recovery: &mut SaveRecovery<DomainState>,
                    host: &mut FakeHost,
                    intent: BoardIntent| {
            handle_board_intent_with_host(
                &temp.store,
                domain,
                model,
                intent,
                recovery,
                false,
                HostKind::Herdr,
                host,
                &mut |_| {},
            )
            .expect("board intent");
        };
        temp.store.fail_next_save();
        step(
            &mut domain,
            &mut model,
            &mut recovery,
            &mut host,
            BoardIntent::Complete,
        );
        assert!(recovery.is_pending(), "the first save failed");
        assert_eq!(host.ran, 0, "nothing launches before the done is durable");
        let resolve = if retry {
            BoardIntent::RetrySave
        } else {
            BoardIntent::CancelSave
        };
        step(&mut domain, &mut model, &mut recovery, &mut host, resolve);
        assert!(!recovery.is_pending());
        let disk = temp.store.load().expect("load");
        if retry {
            assert_eq!(host.ran, 1, "Retry launches exactly once");
            assert_eq!(status_of(&disk, ids[0]), HumanStatus::Done);
            let task = disk.get(ids[1]).expect("task");
            assert_eq!(task.status, HumanStatus::Started);
            assert!(task.dispatch.is_some());
        } else {
            assert_eq!(host.ran, 0, "Cancel launches nothing");
            assert_eq!(status_of(&disk, ids[0]), HumanStatus::Open);
            assert_eq!(status_of(&disk, ids[1]), HumanStatus::Ready);
            step(
                &mut domain,
                &mut model,
                &mut recovery,
                &mut host,
                BoardIntent::SelectNext,
            );
            assert!(domain.take_pending_launches().is_empty());
        }
    }
}

/// The launch succeeded but the save recording it failed: the done and the start are already
/// durable, so the board does not enter save recovery; it says the agent runs unrecorded.
#[test]
fn a_failed_record_save_reports_the_running_agent_without_recovery() {
    let temp = Temp::new("after-record-save", &["builder"]);
    let (mut domain, mut model, ids) = board(&temp, &["first", "second"]);
    let mut host = fake_host(&temp);
    domain
        .assign(ids[1], Some("builder".into()))
        .expect("assign");
    temp.store.reload_merge_save(&mut domain).expect("save");
    link(
        &temp,
        &mut domain,
        &mut model,
        ids[1],
        &[ids[0]],
        HumanStatus::Ready,
    );
    host.fail_save_at_launch = Some(temp.store.clone());
    let (first, second) = (number_of(&domain, ids[0]), number_of(&domain, ids[1]));
    select(&mut domain, &mut model, ids[0]);
    handle(
        &temp,
        &mut domain,
        &mut model,
        BoardIntent::Complete,
        &mut host,
    );
    assert_eq!(host.ran, 1);
    let disk = temp.store.load().expect("load");
    assert_eq!(status_of(&disk, ids[0]), HumanStatus::Done);
    let task = disk.get(ids[1]).expect("task");
    assert_eq!(task.status, HumanStatus::Started);
    assert!(task.dispatch.is_none(), "the record did not save");
    let message = model.message().expect("message").to_string();
    assert!(
        message.starts_with(&format!(
            "T{second} started · @builder is running but its record did not save · worktree "
        )) && message.ends_with(&format!("T{first} done")),
        "{message}"
    );
}

/// The launch fails and the save putting the task back to ready fails too: the done stands,
/// the task is started on disk with no agent, and the status row says so.
#[test]
fn a_failed_launch_whose_rollback_cannot_save_says_it_is_started() {
    let temp = Temp::new("after-rollback-save", &["builder"]);
    let (mut domain, mut model, ids) = board(&temp, &["first", "second"]);
    let mut host = fake_host(&temp);
    host.fail_launch = Some("herdr refused".into());
    host.fail_save_at_launch = Some(temp.store.clone());
    domain
        .assign(ids[1], Some("builder".into()))
        .expect("assign");
    temp.store.reload_merge_save(&mut domain).expect("save");
    link(
        &temp,
        &mut domain,
        &mut model,
        ids[1],
        &[ids[0]],
        HumanStatus::Ready,
    );
    let (first, second) = (number_of(&domain, ids[0]), number_of(&domain, ids[1]));
    select(&mut domain, &mut model, ids[0]);
    handle(
        &temp,
        &mut domain,
        &mut model,
        BoardIntent::Complete,
        &mut host,
    );
    let disk = temp.store.load().expect("load");
    assert_eq!(status_of(&disk, ids[0]), HumanStatus::Done);
    assert_eq!(status_of(&disk, ids[1]), HumanStatus::Started);
    assert_eq!(
        model.message(),
        Some(
            format!(
                "T{second} is started but no agent launched; couldn't save it back to ready: \
                 store I/O error: injected save failure · T{first} done"
            )
            .as_str()
        )
    );
}

/// A released task dispatched before: a gone agent starts it without a relaunch, and Herdr
/// that cannot answer starts it plainly. Neither launches.
#[test]
fn a_released_task_with_an_earlier_dispatch_never_relaunches() {
    for (gone, label) in [(true, "after-gone"), (false, "after-unreachable")] {
        let temp = Temp::new(label, &["builder"]);
        let (mut domain, mut model, ids) = board(&temp, &["first", "second"]);
        let mut host = fake_host(&temp);
        dispatched_before(&temp, &mut domain, &mut model, ids[1], HumanStatus::Ready);
        link(
            &temp,
            &mut domain,
            &mut model,
            ids[1],
            &[ids[0]],
            HumanStatus::Ready,
        );
        host.workspace_gone = gone;
        host.root_failed = !gone;
        let (first, second) = (number_of(&domain, ids[0]), number_of(&domain, ids[1]));
        select(&mut domain, &mut model, ids[0]);
        handle(
            &temp,
            &mut domain,
            &mut model,
            BoardIntent::Complete,
            &mut host,
        );
        assert_eq!(host.ran, 0, "{label}: no launch");
        assert_eq!(host.launched, 0, "{label}: no worktree");
        let disk = temp.store.load().expect("load");
        assert_eq!(status_of(&disk, ids[1]), HumanStatus::Started, "{label}");
        let expected = if gone {
            format!("T{second} started · @builder gone, not relaunched · T{first} done")
        } else {
            format!("T{second} started · T{first} done")
        };
        assert_eq!(model.message(), Some(expected.as_str()), "{label}");
    }
}

#[test]
fn ctrl_s_on_a_waiting_task_asks_first_and_y_starts_it_esc_does_not() {
    let temp = Temp::new("after-ask", &["builder"]);
    let (mut domain, mut model, ids) = board(&temp, &["first", "second"]);
    let mut host = fake_host(&temp);
    link(
        &temp,
        &mut domain,
        &mut model,
        ids[1],
        &[ids[0]],
        HumanStatus::Ready,
    );
    let (first, second) = (number_of(&domain, ids[0]), number_of(&domain, ids[1]));
    select(&mut domain, &mut model, ids[1]);
    let start = ctrl_s(&model);
    handle(&temp, &mut domain, &mut model, start.clone(), &mut host);
    let waiting = model
        .dispatch_prompt()
        .and_then(|prompt| prompt.start_anyway.clone())
        .expect("the start-anyway card")
        .waiting;
    assert_eq!(
        waiting,
        vec![format!("T{second} runs after T{first} (open)")]
    );
    assert_eq!(status_of(&domain, ids[1]), HumanStatus::Ready);
    handle(
        &temp,
        &mut domain,
        &mut model,
        BoardIntent::CancelDispatch,
        &mut host,
    );
    assert!(model.dispatch_prompt().is_none());
    assert_eq!(
        status_of(&temp.store.load().expect("load"), ids[1]),
        HumanStatus::Ready
    );

    handle(&temp, &mut domain, &mut model, start, &mut host);
    handle(
        &temp,
        &mut domain,
        &mut model,
        BoardIntent::ConfirmDispatch,
        &mut host,
    );
    assert_eq!(
        status_of(&temp.store.load().expect("load"), ids[1]),
        HumanStatus::Started
    );
    assert!(!model.start_anyway, "the pass is one start only");
}

#[test]
fn deleting_a_prerequisite_unlinks_says_so_and_undo_restores_the_link() {
    let temp = Temp::new("after-delete", &["builder"]);
    let (mut domain, mut model, ids) = board(&temp, &["first", "second"]);
    let mut host = fake_host(&temp);
    link(
        &temp,
        &mut domain,
        &mut model,
        ids[1],
        &[ids[0]],
        HumanStatus::Ready,
    );
    let (first, second) = (number_of(&domain, ids[0]), number_of(&domain, ids[1]));
    select(&mut domain, &mut model, ids[0]);
    handle(
        &temp,
        &mut domain,
        &mut model,
        BoardIntent::SoftDelete,
        &mut host,
    );
    handle(
        &temp,
        &mut domain,
        &mut model,
        BoardIntent::SoftDelete,
        &mut host,
    );
    let disk = temp.store.load().expect("load");
    assert!(disk.get(ids[0]).expect("task").soft_deleted);
    assert!(disk.get(ids[1]).expect("task").after.is_empty());
    assert_eq!(
        status_of(&disk, ids[1]),
        HumanStatus::Ready,
        "no auto-start"
    );
    assert_eq!(
        model.message(),
        Some(format!("T{second} no longer waits (T{first} deleted)").as_str())
    );
    handle(&temp, &mut domain, &mut model, BoardIntent::Undo, &mut host);
    let disk = temp.store.load().expect("load");
    assert!(!disk.get(ids[0]).expect("task").soft_deleted);
    assert_eq!(disk.get(ids[1]).expect("task").after, vec![first]);
}

#[test]
fn the_cleanup_card_starts_what_its_done_released() {
    let temp = Temp::new("after-cleanup", &["builder"]);
    let (mut domain, mut model, ids) = board(&temp, &["first", "second"]);
    let mut host = fake_host(&temp);
    host.cleanup = true;
    dispatched_before(&temp, &mut domain, &mut model, ids[0], HumanStatus::Review);
    link(
        &temp,
        &mut domain,
        &mut model,
        ids[1],
        &[ids[0]],
        HumanStatus::Ready,
    );
    let (first, second) = (number_of(&domain, ids[0]), number_of(&domain, ids[1]));
    select(&mut domain, &mut model, ids[0]);
    handle(
        &temp,
        &mut domain,
        &mut model,
        BoardIntent::Complete,
        &mut host,
    );
    assert!(model.cleanup_prompt().is_some(), "the cleanup card opens");
    handle(
        &temp,
        &mut domain,
        &mut model,
        BoardIntent::KeepCleanup,
        &mut host,
    );
    let disk = temp.store.load().expect("load");
    assert_eq!(status_of(&disk, ids[0]), HumanStatus::Done);
    assert_eq!(status_of(&disk, ids[1]), HumanStatus::Started);
    assert_eq!(
        model.message(),
        Some(format!("done T{first} · worktree kept · T{second} started · T{first} done").as_str())
    );
}

#[test]
fn chain_in_order_follows_the_mark_order_as_one_undo() {
    let temp = Temp::new("after-chain", &["builder"]);
    let (mut domain, mut model, ids) = board(&temp, &["first", "second", "third"]);
    let mut host = fake_host(&temp);
    apply_intent(&mut domain, &mut model, BoardIntent::ToggleMarkMode, None).expect("marks");
    for id in [ids[2], ids[0], ids[1]] {
        select(&mut domain, &mut model, id);
        apply_intent(&mut domain, &mut model, BoardIntent::MarkToggle, None).expect("mark");
    }
    // Through the palette, which owns input while it lists the command.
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
        .position(|command| command.label == "chain marked tasks in order")
        .expect("the open palette offers chain in order");
    handle(
        &temp,
        &mut domain,
        &mut model,
        BoardIntent::SelectCommand(index),
        &mut host,
    );
    let disk = temp.store.load().expect("load");
    let n = |id| number_of(&disk, id);
    assert_eq!(disk.get(ids[0]).expect("task").after, vec![n(ids[2])]);
    assert_eq!(disk.get(ids[1]).expect("task").after, vec![n(ids[0])]);
    assert!(disk.get(ids[2]).expect("task").after.is_empty());
    assert_eq!(
        model.message(),
        Some(format!("chained T{} → T{} → T{}", n(ids[2]), n(ids[0]), n(ids[1])).as_str())
    );
    handle(&temp, &mut domain, &mut model, BoardIntent::Undo, &mut host);
    let disk = temp.store.load().expect("load");
    assert!(ids
        .iter()
        .all(|id| disk.get(*id).expect("task").after.is_empty()));
}

#[test]
fn the_task_picker_keys() {
    let temp = Temp::new("after-keys", &["builder"]);
    let (mut domain, mut model, ids) = board(&temp, &["first", "second"]);
    let mut host = fake_host(&temp);
    select(&mut domain, &mut model, ids[1]);
    handle(
        &temp,
        &mut domain,
        &mut model,
        BoardIntent::OpenAfterPicker,
        &mut host,
    );
    for (code, modifiers, intent) in [
        (
            KeyCode::Enter,
            KeyModifiers::NONE,
            BoardIntent::AfterPickerPin,
        ),
        (
            KeyCode::Enter,
            KeyModifiers::SHIFT,
            BoardIntent::ConfirmListPicker,
        ),
        (
            KeyCode::Char('x'),
            KeyModifiers::CONTROL,
            BoardIntent::AfterPickerClear,
        ),
        (
            KeyCode::Char('j'),
            KeyModifiers::CONTROL,
            BoardIntent::ShiftEnterAsCtrlJ,
        ),
        (
            KeyCode::Char(' '),
            KeyModifiers::NONE,
            BoardIntent::ListPickerQueryInsert(' '),
        ),
        (
            KeyCode::Esc,
            KeyModifiers::NONE,
            BoardIntent::CancelListPicker,
        ),
    ] {
        assert_eq!(
            picker_key(&model, code, modifiers),
            intent,
            "{code:?} {modifiers:?}"
        );
    }
    // A typed space searches: `login timeout` is two words of one query.
    for character in "rst fi".chars() {
        let intent = picker_key(&model, KeyCode::Char(character), KeyModifiers::NONE);
        handle(&temp, &mut domain, &mut model, intent, &mut host);
    }
    assert_eq!(model.list_picker_query(), Some("rst fi"));
    assert_eq!(
        picker_labels(&model),
        vec![format!("T{} first", number_of(&domain, ids[0]))]
    );
    // ctrl+j is a terminal sending Shift+Enter as Ctrl+J: the hint, no save.
    handle(
        &temp,
        &mut domain,
        &mut model,
        BoardIntent::ShiftEnterAsCtrlJ,
        &mut host,
    );
    assert_eq!(model.list_picker_kind(), Some(ListPickerKind::After));
    assert_eq!(
        model.message(),
        Some(crate::ui::board::SHIFT_ENTER_AS_CTRL_J_HINT)
    );
}

#[test]
fn the_task_picker_searches_pins_several_and_refuses_a_loop() {
    let temp = Temp::new("after-picker", &["builder"]);
    let (mut domain, mut model, ids) = board(&temp, &["first", "second", "third"]);
    let mut host = fake_host(&temp);
    let n = |domain: &DomainState, index: usize| number_of(domain, ids[index]);
    select(&mut domain, &mut model, ids[1]);
    handle(
        &temp,
        &mut domain,
        &mut model,
        BoardIntent::OpenAfterPicker,
        &mut host,
    );
    assert_eq!(model.list_picker_kind(), Some(ListPickerKind::After));
    assert_eq!(
        model.after_picker_title(),
        Some(format!("T{} runs after", n(&domain, 1)).as_str())
    );
    assert!(
        picker_labels(&model).is_empty(),
        "an empty query lists no tasks"
    );
    paste_query(&temp, &mut domain, &mut model, "i");
    assert_eq!(
        picker_labels(&model),
        vec![
            format!("T{} first", n(&domain, 0)),
            format!("T{} third", n(&domain, 2)),
        ],
        "the task itself is not offered"
    );
    let enter = picker_key(&model, KeyCode::Enter, KeyModifiers::NONE);
    assert_eq!(enter, BoardIntent::AfterPickerPin);
    handle(&temp, &mut domain, &mut model, enter.clone(), &mut host);
    assert_eq!(
        model.list_picker_query(),
        Some(""),
        "pinning clears the query"
    );
    paste_query(&temp, &mut domain, &mut model, "i");
    handle(&temp, &mut domain, &mut model, enter, &mut host);
    assert_eq!(
        picker_labels(&model),
        vec![
            format!("✓ T{} first", n(&domain, 0)),
            format!("✓ T{} third", n(&domain, 2)),
        ],
        "Enter moves each match into the pinned list"
    );
    assert!(
        temp.store
            .load()
            .expect("load")
            .get(ids[1])
            .expect("task")
            .after
            .is_empty(),
        "Enter never saves"
    );
    let save = picker_key(&model, KeyCode::Enter, KeyModifiers::SHIFT);
    assert_eq!(save, BoardIntent::ConfirmListPicker);
    handle(&temp, &mut domain, &mut model, save, &mut host);
    let disk = temp.store.load().expect("load");
    assert_eq!(
        disk.get(ids[1]).expect("task").after,
        vec![n(&disk, 0), n(&disk, 2)]
    );

    // T1 after T2 would close a loop: refused, the picker stays open.
    select(&mut domain, &mut model, ids[0]);
    handle(
        &temp,
        &mut domain,
        &mut model,
        BoardIntent::OpenAfterPicker,
        &mut host,
    );
    let second = n(&domain, 1);
    paste_query(&temp, &mut domain, &mut model, &format!("T{second}"));
    handle(
        &temp,
        &mut domain,
        &mut model,
        BoardIntent::AfterPickerPin,
        &mut host,
    );
    handle(
        &temp,
        &mut domain,
        &mut model,
        BoardIntent::ConfirmListPicker,
        &mut host,
    );
    assert_eq!(
        model.message(),
        Some(format!("T{} already runs after T{}", n(&domain, 1), n(&domain, 0)).as_str())
    );
    assert_eq!(model.list_picker_kind(), Some(ListPickerKind::After));
    assert!(temp
        .store
        .load()
        .expect("load")
        .get(ids[0])
        .expect("task")
        .after
        .is_empty());
}

#[test]
fn the_task_picker_query_matches_the_number_and_title_words() {
    let temp = Temp::new("after-query", &["builder"]);
    let (mut domain, mut model, ids) =
        board(&temp, &["Fix login timeout", "Logout button", "target"]);
    let mut host = fake_host(&temp);
    let n = |index: usize| number_of(&domain, ids[index]);
    let (login, logout) = (n(0), n(1));
    select(&mut domain, &mut model, ids[2]);
    handle(
        &temp,
        &mut domain,
        &mut model,
        BoardIntent::OpenAfterPicker,
        &mut host,
    );
    for (query, expected) in [
        (
            format!("{login}"),
            vec![format!("T{login} Fix login timeout")],
        ),
        (
            format!("t{logout}"),
            vec![format!("T{logout} Logout button")],
        ),
        (
            "LOG".to_string(),
            vec![
                format!("T{login} Fix login timeout"),
                format!("T{logout} Logout button"),
            ],
        ),
        (
            "login fix".to_string(),
            vec![format!("T{login} Fix login timeout")],
        ),
        ("nothing".to_string(), Vec::new()),
    ] {
        while model
            .list_picker_query()
            .is_some_and(|query| !query.is_empty())
        {
            handle(
                &temp,
                &mut domain,
                &mut model,
                BoardIntent::ListPickerQueryBackspace,
                &mut host,
            );
        }
        paste_query(&temp, &mut domain, &mut model, &query);
        assert_eq!(picker_labels(&model), expected, "query {query:?}");
    }
}

/// The reported bug: unticking the only link and pressing Enter kept it.
#[test]
fn unpinning_every_task_and_saving_clears_the_list() {
    let temp = Temp::new("after-unpin", &["builder"]);
    let (mut domain, mut model, ids) = board(&temp, &["first", "second"]);
    let mut host = fake_host(&temp);
    link(
        &temp,
        &mut domain,
        &mut model,
        ids[1],
        &[ids[0]],
        HumanStatus::Open,
    );
    select(&mut domain, &mut model, ids[1]);
    for intent in [BoardIntent::OpenAfterPicker, BoardIntent::AfterPickerPin] {
        handle(&temp, &mut domain, &mut model, intent, &mut host);
    }
    assert!(picker_labels(&model).is_empty(), "nothing pinned");
    handle(
        &temp,
        &mut domain,
        &mut model,
        BoardIntent::ConfirmListPicker,
        &mut host,
    );
    let disk = temp.store.load().expect("load");
    assert!(disk.get(ids[1]).expect("task").after.is_empty());
    assert_eq!(
        model.message(),
        Some(format!("T{} runs after nothing", number_of(&disk, ids[1])).as_str())
    );
}

#[test]
fn ctrl_x_unpins_every_task() {
    let temp = Temp::new("after-clear-all", &["builder"]);
    let (mut domain, mut model, ids) = board(&temp, &["first", "second", "third"]);
    let mut host = fake_host(&temp);
    link(
        &temp,
        &mut domain,
        &mut model,
        ids[2],
        &[ids[0], ids[1]],
        HumanStatus::Open,
    );
    select(&mut domain, &mut model, ids[2]);
    handle(
        &temp,
        &mut domain,
        &mut model,
        BoardIntent::OpenAfterPicker,
        &mut host,
    );
    assert_eq!(picker_labels(&model).len(), 2);
    let clear = picker_key(&model, KeyCode::Char('x'), KeyModifiers::CONTROL);
    assert_eq!(clear, BoardIntent::AfterPickerClear);
    handle(&temp, &mut domain, &mut model, clear, &mut host);
    assert!(picker_labels(&model).is_empty());
    handle(
        &temp,
        &mut domain,
        &mut model,
        BoardIntent::ConfirmListPicker,
        &mut host,
    );
    let disk = temp.store.load().expect("load");
    assert!(disk.get(ids[2]).expect("task").after.is_empty());
}

#[test]
fn enter_unpins_a_pinned_done_prerequisite() {
    let temp = Temp::new("after-done-pin", &["builder"]);
    let (mut domain, mut model, ids) = board(&temp, &["first", "second", "third"]);
    let mut host = fake_host(&temp);
    link(
        &temp,
        &mut domain,
        &mut model,
        ids[2],
        &[ids[0], ids[1]],
        HumanStatus::Open,
    );
    domain.set_status(ids[0], HumanStatus::Done).expect("done");
    temp.store.reload_merge_save(&mut domain).expect("save");
    model.sync_from_domain(&domain);
    let (first, second) = (number_of(&domain, ids[0]), number_of(&domain, ids[1]));
    select(&mut domain, &mut model, ids[2]);
    handle(
        &temp,
        &mut domain,
        &mut model,
        BoardIntent::OpenAfterPicker,
        &mut host,
    );
    assert_eq!(
        picker_labels(&model),
        vec![
            format!("✓ T{first} first · done"),
            format!("✓ T{second} second"),
        ],
        "a done prerequisite shows pinned"
    );
    handle(
        &temp,
        &mut domain,
        &mut model,
        BoardIntent::AfterPickerPin,
        &mut host,
    );
    assert_eq!(picker_labels(&model), vec![format!("✓ T{second} second")]);
    handle(
        &temp,
        &mut domain,
        &mut model,
        BoardIntent::ConfirmListPicker,
        &mut host,
    );
    let disk = temp.store.load().expect("load");
    assert_eq!(disk.get(ids[2]).expect("task").after, vec![second]);
}

#[test]
fn the_task_picker_keeps_one_size_and_scrolls_its_matches() {
    let temp = Temp::new("after-scroll", &["builder"]);
    let titles: Vec<String> = (0..20).map(|index| format!("login {index}")).collect();
    let mut all: Vec<&str> = titles.iter().map(String::as_str).collect();
    all.push("target");
    let (mut domain, mut model, ids) = board(&temp, &all);
    let mut host = fake_host(&temp);
    select(&mut domain, &mut model, ids[20]);
    handle(
        &temp,
        &mut domain,
        &mut model,
        BoardIntent::OpenAfterPicker,
        &mut host,
    );
    let area = ratatui_core::layout::Rect::new(0, 0, 100, 40);
    let card = |model: &BoardModel| {
        let hits = crate::ui::board::board_hit_map(area, model);
        let card = hits
            .regions
            .iter()
            .find(|hit| hit.target == QueueHitTarget::ModalChrome)
            .map(|hit| hit.area)
            .expect("card");
        let rows: Vec<usize> = hits
            .regions
            .iter()
            .filter_map(|hit| match hit.target {
                QueueHitTarget::ListPickerOption(index) => Some(index),
                _ => None,
            })
            .collect();
        (card, rows)
    };
    let (empty, _) = card(&model);
    paste_query(&temp, &mut domain, &mut model, "login 2");
    let (few, few_rows) = card(&model);
    assert!(
        few_rows.len() < 8,
        "fewer matches than the window: {few_rows:?}"
    );
    handle(
        &temp,
        &mut domain,
        &mut model,
        BoardIntent::ListPickerQueryBackspace,
        &mut host,
    );
    let (many, many_rows) = card(&model);
    assert_eq!(
        empty, few,
        "the card keeps its size whatever the match count"
    );
    assert_eq!(few, many);
    assert_eq!(
        many_rows,
        (0..8).collect::<Vec<_>>(),
        "a fixed match window"
    );
    for _ in 0..10 {
        handle(
            &temp,
            &mut domain,
            &mut model,
            BoardIntent::ListPickerNext,
            &mut host,
        );
    }
    let (_, scrolled) = card(&model);
    assert_eq!(
        scrolled,
        (3..11).collect::<Vec<_>>(),
        "the window follows the cursor"
    );
}

#[test]
fn a_click_on_a_footer_before_number_opens_that_task() {
    let temp = Temp::new("before-click", &["builder"]);
    let (mut domain, mut model, ids) = board(&temp, &["first", "second", "third"]);
    let mut host = fake_host(&temp);
    for waiting in [ids[1], ids[2]] {
        link(
            &temp,
            &mut domain,
            &mut model,
            waiting,
            &[ids[0]],
            HumanStatus::Open,
        );
    }
    for target in [ids[1], ids[2]] {
        select(&mut domain, &mut model, ids[0]);
        // A page left parked rebinds to the selection; otherwise Enter opens it.
        if model.input_mode() != BoardInputMode::TaskPage {
            handle(
                &temp,
                &mut domain,
                &mut model,
                BoardIntent::OpenTaskPage,
                &mut host,
            );
        }
        assert_eq!(model.edit_target(), Some(ids[0]));
        let number = number_of(&domain, target);
        let clicks = before_clicks(&model);
        assert_eq!(
            clicks.len(),
            2,
            "each before number is its own click target"
        );
        let (_, (x, y)) = clicks
            .into_iter()
            .find(|(n, _)| *n == number)
            .expect("a hit for this number");
        let intent = crate::ui::mouse::map_board_mouse(
            &model,
            &crate::ui::board::board_hit_map(
                ratatui_core::layout::Rect::new(0, 0, 100, 30),
                &model,
            ),
            crate::ui::mouse::left_click(x, y),
        )
        .expect("the click maps");
        assert_eq!(intent, BoardIntent::OpenBeforeTask(number));
        handle(&temp, &mut domain, &mut model, intent, &mut host);
        assert_eq!(model.input_mode(), BoardInputMode::TaskPage);
        assert_eq!(model.edit_target(), Some(target));
        assert_eq!(model.selected_id(), Some(target));
        handle(
            &temp,
            &mut domain,
            &mut model,
            BoardIntent::CloseLayer,
            &mut host,
        );
    }

    // A task in another project moves the board there, so the selection can follow.
    let elsewhere = domain
        .create(
            "elsewhere",
            None,
            TaskScope::Project {
                path: "/repos/other".into(),
            },
            ProvenanceOrigin::Manual,
            None,
        )
        .expect("create task");
    domain
        .set_after(elsewhere, &[number_of(&domain, ids[1])])
        .expect("after");
    temp.store.reload_merge_save(&mut domain).expect("save");
    model.sync_from_domain(&domain);
    let number = number_of(&domain, elsewhere);
    handle(
        &temp,
        &mut domain,
        &mut model,
        BoardIntent::OpenBeforeTask(number),
        &mut host,
    );
    assert_eq!(model.edit_target(), Some(elsewhere));
    assert_eq!(model.selected_id(), Some(elsewhere));
    assert!(model.visible_ids().contains(&elsewhere));
}

#[test]
fn an_archived_task_is_not_a_footer_before_link() {
    let temp = Temp::new("before-archived", &["builder"]);
    let (mut domain, mut model, ids) = board(&temp, &["first", "second"]);
    let mut host = fake_host(&temp);
    link(
        &temp,
        &mut domain,
        &mut model,
        ids[1],
        &[ids[0]],
        HumanStatus::Open,
    );
    domain.archive_task(ids[1]).expect("archive");
    temp.store.reload_merge_save(&mut domain).expect("save");
    model.sync_from_domain(&domain);
    select(&mut domain, &mut model, ids[0]);
    handle(
        &temp,
        &mut domain,
        &mut model,
        BoardIntent::OpenTaskPage,
        &mut host,
    );
    assert!(before_clicks(&model).is_empty());
    let (screen, _) = board_screen(&model, 100, 30);
    assert!(!screen.contains("before T"), "{screen}");
}

/// A before link to a task the board does not paint (a done task, drawer shut) opens its
/// page without moving the selection; the page's pickers still act on the page's task
/// (the reducer binds the selection to the focused page's task before each intent).
#[test]
fn a_page_opened_from_a_before_link_acts_on_its_own_task() {
    let temp = Temp::new("before-hidden", &["builder"]);
    let (mut domain, mut model, ids) = board(&temp, &["first", "second", "third"]);
    let mut host = fake_host(&temp);
    link(
        &temp,
        &mut domain,
        &mut model,
        ids[1],
        &[ids[0], ids[2]],
        HumanStatus::Open,
    );
    domain.set_status(ids[1], HumanStatus::Done).expect("done");
    temp.store.reload_merge_save(&mut domain).expect("save");
    model.sync_from_domain(&domain);
    assert!(!model.visible_ids().contains(&ids[1]), "the drawer is shut");
    let second = number_of(&domain, ids[1]);
    select(&mut domain, &mut model, ids[0]);
    for intent in [
        BoardIntent::OpenTaskPage,
        BoardIntent::OpenBeforeTask(second),
    ] {
        handle(&temp, &mut domain, &mut model, intent, &mut host);
    }
    assert_eq!(model.edit_target(), Some(ids[1]));
    assert_eq!(
        model.selected_id(),
        Some(ids[0]),
        "the selection stays painted"
    );
    apply_intent(&mut domain, &mut model, BoardIntent::OpenAfterPicker, None).expect("open picker");
    assert_eq!(
        model.after_picker_title(),
        Some(format!("T{second} runs after").as_str())
    );
    for intent in [BoardIntent::AfterPickerPin, BoardIntent::ConfirmListPicker] {
        handle(&temp, &mut domain, &mut model, intent, &mut host);
    }
    let disk = temp.store.load().expect("load");
    assert_eq!(
        disk.get(ids[1]).expect("task").after,
        vec![number_of(&disk, ids[2])]
    );
    assert!(disk.get(ids[0]).expect("task").after.is_empty());
}

#[test]
fn unpinning_the_last_pinned_task_keeps_the_rest_and_saves_them() {
    let temp = Temp::new("after-unpin-last", &["builder"]);
    let (mut domain, mut model, ids) = board(&temp, &["first", "second", "third"]);
    let mut host = fake_host(&temp);
    link(
        &temp,
        &mut domain,
        &mut model,
        ids[2],
        &[ids[0], ids[1]],
        HumanStatus::Open,
    );
    select(&mut domain, &mut model, ids[2]);
    for intent in [
        BoardIntent::OpenAfterPicker,
        BoardIntent::ListPickerNext,
        BoardIntent::AfterPickerPin,
    ] {
        handle(&temp, &mut domain, &mut model, intent, &mut host);
    }
    let first = number_of(&domain, ids[0]);
    assert_eq!(
        model
            .selected_list_picker_option()
            .map(|(_, option)| option.label),
        Some(format!("✓ T{first} first")),
        "back on the task still pinned"
    );
    handle(
        &temp,
        &mut domain,
        &mut model,
        BoardIntent::ConfirmListPicker,
        &mut host,
    );
    let disk = temp.store.load().expect("load");
    assert_eq!(disk.get(ids[2]).expect("task").after, vec![first]);
}

#[test]
fn a_click_on_a_task_picker_row_pins_without_saving() {
    let temp = Temp::new("after-click", &["builder"]);
    let (mut domain, mut model, ids) = board(&temp, &["first", "second"]);
    let mut host = fake_host(&temp);
    select(&mut domain, &mut model, ids[1]);
    handle(
        &temp,
        &mut domain,
        &mut model,
        BoardIntent::OpenAfterPicker,
        &mut host,
    );
    let first = number_of(&domain, ids[0]);
    paste_query(&temp, &mut domain, &mut model, &first.to_string());
    let area = ratatui_core::layout::Rect::new(0, 0, 100, 30);
    let hits = crate::ui::board::board_hit_map(area, &model);
    let row = hits
        .regions
        .iter()
        .find(|hit| hit.target == QueueHitTarget::ListPickerOption(0))
        .expect("the match row");
    let intent = crate::ui::mouse::map_board_mouse(
        &model,
        &hits,
        crate::ui::mouse::left_click(row.area.x + 2, row.area.y),
    )
    .expect("the click maps");
    assert!(!crate::ui::board::board_intent_may_persist(&model, &intent));
    handle(&temp, &mut domain, &mut model, intent, &mut host);
    assert_eq!(model.list_picker_kind(), Some(ListPickerKind::After));
    assert_eq!(picker_labels(&model), vec![format!("✓ T{first} first")]);
    assert!(temp
        .store
        .load()
        .expect("load")
        .get(ids[1])
        .expect("task")
        .after
        .is_empty());
}

#[test]
fn the_task_picker_on_a_marked_set_saves_one_undo_step() {
    let temp = Temp::new("after-marked", &["builder"]);
    let (mut domain, mut model, ids) = board(&temp, &["first", "second", "third"]);
    let mut host = fake_host(&temp);
    apply_intent(&mut domain, &mut model, BoardIntent::ToggleMarkMode, None).expect("mark");
    for id in [ids[1], ids[2]] {
        select(&mut domain, &mut model, id);
        apply_intent(&mut domain, &mut model, BoardIntent::MarkToggle, None).expect("mark");
    }
    handle(
        &temp,
        &mut domain,
        &mut model,
        BoardIntent::OpenAfterPicker,
        &mut host,
    );
    assert_eq!(model.after_picker_title(), Some("2 tasks run after"));
    let first = number_of(&domain, ids[0]);
    paste_query(&temp, &mut domain, &mut model, &first.to_string());
    handle(
        &temp,
        &mut domain,
        &mut model,
        BoardIntent::AfterPickerPin,
        &mut host,
    );
    handle(
        &temp,
        &mut domain,
        &mut model,
        BoardIntent::ConfirmListPicker,
        &mut host,
    );
    let disk = temp.store.load().expect("load");
    for id in [ids[1], ids[2]] {
        assert_eq!(disk.get(id).expect("task").after, vec![first]);
    }
    assert!(matches!(
        domain.last_undo(),
        Some(UndoEntry::Batch { entries }) if entries.len() == 2
    ));
    handle(&temp, &mut domain, &mut model, BoardIntent::Undo, &mut host);
    let disk = temp.store.load().expect("load");
    assert!([ids[1], ids[2]]
        .iter()
        .all(|id| disk.get(*id).expect("task").after.is_empty()));
}

#[test]
fn long_task_picker_rows_wrap_instead_of_clipping() {
    let temp = Temp::new("after-wrap", &["builder"]);
    let long = "Refactor the session expiry handling so idle tabs log out cleanly everywhere";
    let (mut domain, mut model, ids) = board(&temp, &[long, "target"]);
    let mut host = fake_host(&temp);
    link(
        &temp,
        &mut domain,
        &mut model,
        ids[1],
        &[ids[0]],
        HumanStatus::Open,
    );
    domain.set_status(ids[0], HumanStatus::Done).expect("done");
    temp.store.reload_merge_save(&mut domain).expect("save");
    model.sync_from_domain(&domain);
    select(&mut domain, &mut model, ids[1]);
    handle(
        &temp,
        &mut domain,
        &mut model,
        BoardIntent::OpenAfterPicker,
        &mut host,
    );
    let (screen, _) = board_screen(&model, 60, 30);
    assert!(screen.contains("everywhere · done"), "{screen}");
}

#[test]
fn the_page_after_field_saves_with_the_edit() {
    let temp = Temp::new("after-page", &["builder"]);
    let (mut domain, mut model, ids) = board(&temp, &["first", "second"]);
    let mut host = fake_host(&temp);
    select(&mut domain, &mut model, ids[1]);
    for intent in [
        BoardIntent::OpenTaskPage,
        BoardIntent::BeginEditTitle,
        BoardIntent::FocusFormField(crate::ui::capture::CaptureField::After),
    ] {
        handle(&temp, &mut domain, &mut model, intent, &mut host);
    }
    assert_eq!(model.input_mode(), BoardInputMode::SelectAfter);
    handle(
        &temp,
        &mut domain,
        &mut model,
        BoardIntent::OpenAfterPicker,
        &mut host,
    );
    let first = number_of(&domain, ids[0]);
    paste_query(&temp, &mut domain, &mut model, &first.to_string());
    handle(
        &temp,
        &mut domain,
        &mut model,
        BoardIntent::AfterPickerPin,
        &mut host,
    );
    handle(
        &temp,
        &mut domain,
        &mut model,
        BoardIntent::ConfirmListPicker,
        &mut host,
    );
    assert_eq!(
        model.input_mode(),
        BoardInputMode::SelectAfter,
        "back on the field"
    );
    assert!(
        temp.store
            .load()
            .expect("load")
            .get(ids[1])
            .expect("task")
            .after
            .is_empty(),
        "a draft until the edit saves"
    );
    handle(
        &temp,
        &mut domain,
        &mut model,
        BoardIntent::ConfirmEdit,
        &mut host,
    );
    let disk = temp.store.load().expect("load");
    let task = disk.get(ids[1]).expect("task");
    assert_eq!(task.after, vec![number_of(&disk, ids[0])]);
    assert_eq!(
        crate::activity::paper_trail(task)[0].text,
        "after edited",
        "one edit event names the field"
    );
}

/// A task-picker change from the open task page whose save failed and was retried reaches
/// the page's form, so a later page save keeps the link instead of reverting it.
#[test]
fn a_retried_picker_save_syncs_the_page_form_after() {
    let temp = Temp::new("after-retry", &["builder"]);
    let (mut domain, mut model, ids) = board(&temp, &["first", "second"]);
    let mut host = fake_host(&temp);
    let first = number_of(&domain, ids[0]);
    select(&mut domain, &mut model, ids[1]);
    for intent in [BoardIntent::OpenTaskPage, BoardIntent::OpenAfterPicker] {
        handle(&temp, &mut domain, &mut model, intent, &mut host);
    }
    paste_query(&temp, &mut domain, &mut model, &first.to_string());
    handle(
        &temp,
        &mut domain,
        &mut model,
        BoardIntent::AfterPickerPin,
        &mut host,
    );
    let mut recovery = SaveRecovery::new();
    let baseline = domain.clone();
    apply_board_intent_with_save_recovery(
        &mut domain,
        &mut model,
        &mut recovery,
        BoardSaveContext {
            baseline,
            intent: BoardIntent::ConfirmListPicker,
            snapshot: None,
        },
        |_| Err("disk full".into()),
    )
    .expect("failed save enters recovery");
    assert!(recovery.is_pending());
    apply_board_intent_with_save_recovery(
        &mut domain,
        &mut model,
        &mut recovery,
        BoardSaveContext {
            baseline: DomainState::new(),
            intent: BoardIntent::RetrySave,
            snapshot: None,
        },
        |state| {
            temp.store
                .reload_merge_save(state)
                .map_err(|error| error.to_string())
        },
    )
    .expect("retry");
    assert!(!recovery.is_pending());
    for intent in [
        BoardIntent::BeginEditTitle,
        BoardIntent::EditInsertText(" renamed".into()),
        BoardIntent::ConfirmEdit,
    ] {
        handle(&temp, &mut domain, &mut model, intent, &mut host);
    }
    let disk = temp.store.load().expect("load");
    let task = disk.get(ids[1]).expect("task");
    assert_eq!(task.title, "second renamed");
    assert_eq!(task.after, vec![first], "the page save kept the link");
}

#[test]
fn quick_add_w_runs_after_a_task_and_refuses_unknown_or_done_keeping_the_draft() {
    let temp = Temp::new("after-quick-add", &["builder"]);
    let (mut domain, mut model, ids) = board(&temp, &["first"]);
    let mut host = fake_host(&temp);
    let first = number_of(&domain, ids[0]);
    let type_line =
        |domain: &mut DomainState, model: &mut BoardModel, host: &mut FakeHost, text: &str| {
            handle(&temp, domain, model, BoardIntent::OpenCapture, host);
            let text = BoardIntent::QuickAddInsertText(text.to_string());
            handle(&temp, domain, model, text, host);
            handle(&temp, domain, model, BoardIntent::QuickAddSave, host);
        };
    let done = {
        let id = domain
            .create(
                "already done",
                None,
                TaskScope::Project {
                    path: PROJECT.into(),
                },
                ProvenanceOrigin::Manual,
                None,
            )
            .expect("create");
        temp.store.reload_merge_save(&mut domain).expect("save");
        domain.set_status(id, HumanStatus::Done).expect("done");
        temp.store.reload_merge_save(&mut domain).expect("save");
        model.sync_from_domain(&domain);
        number_of(&domain, id)
    };
    for (line, refusal) in [
        (
            "Waits !w T99".to_string(),
            "T99 is not on the board".to_string(),
        ),
        (
            format!("Waits !w T{done}"),
            format!("T{done} is already done"),
        ),
    ] {
        type_line(&mut domain, &mut model, &mut host, &line);
        assert_eq!(model.message(), Some(refusal.as_str()));
        assert_eq!(
            model.input_mode(),
            BoardInputMode::QuickAdd,
            "the draft stays"
        );
        handle(
            &temp,
            &mut domain,
            &mut model,
            BoardIntent::CancelQuickAdd,
            &mut host,
        );
    }
    type_line(
        &mut domain,
        &mut model,
        &mut host,
        &format!("Waits !w {first}"),
    );
    let disk = temp.store.load().expect("load");
    let created = disk
        .tasks()
        .iter()
        .find(|task| task.title == "Waits")
        .expect("created");
    assert_eq!(created.after, vec![first]);
}

/// `!w` carried onto the expanded quick-add page saves with the form; a prerequisite done
/// before that save refuses it and keeps the page open.
#[test]
fn quick_add_w_survives_expanding_and_saves_from_the_page() {
    let temp = Temp::new("after-expand", &["builder"]);
    let (mut domain, mut model, ids) = board(&temp, &["first", "second"]);
    let mut host = fake_host(&temp);
    let (first, second) = (number_of(&domain, ids[0]), number_of(&domain, ids[1]));
    let expand =
        |domain: &mut DomainState, model: &mut BoardModel, host: &mut FakeHost, text: &str| {
            handle(&temp, domain, model, BoardIntent::OpenCapture, host);
            let text = BoardIntent::QuickAddInsertText(text.to_string());
            handle(&temp, domain, model, text, host);
            handle(&temp, domain, model, BoardIntent::ExpandQuickAdd, host);
        };
    expand(
        &mut domain,
        &mut model,
        &mut host,
        &format!("Expanded !w T{first}"),
    );
    handle(
        &temp,
        &mut domain,
        &mut model,
        BoardIntent::ConfirmEdit,
        &mut host,
    );
    let disk = temp.store.load().expect("load");
    let created = disk
        .tasks()
        .iter()
        .find(|task| task.title == "Expanded")
        .expect("created from the page");
    assert_eq!(created.after, vec![first]);

    expand(
        &mut domain,
        &mut model,
        &mut host,
        &format!("Late !w T{second}"),
    );
    domain.set_status(ids[1], HumanStatus::Done).expect("done");
    temp.store.reload_merge_save(&mut domain).expect("save");
    let mode = model.input_mode();
    handle(
        &temp,
        &mut domain,
        &mut model,
        BoardIntent::ConfirmEdit,
        &mut host,
    );
    assert_eq!(
        model.message(),
        Some(format!("T{second} is already done").as_str())
    );
    assert_eq!(model.input_mode(), mode, "the page stays open");
    assert!(temp
        .store
        .load()
        .expect("load")
        .tasks()
        .iter()
        .all(|task| task.title != "Late"));
}

/// Two that did not come yet and start alike are told apart, in the picker as on the row.
#[test]
fn two_missing_prerequisites_never_share_a_name() {
    let temp = Temp::new("after-alike", &["builder"]);
    let (mut domain, mut model, ids) = board(&temp, &["first", "second"]);
    let alike = [
        "a3f20000-0000-4000-8000-000000000001",
        "a3f2c000-0000-4000-8000-000000000001",
    ];
    for id in alike {
        let id = uuid::Uuid::parse_str(id).expect("id");
        domain.add_after_id(ids[1], id).expect("link");
    }
    domain
        .set_status(ids[1], HumanStatus::Ready)
        .expect("ready");
    model.sync_from_domain(&domain);
    let (screen, _) = board_screen(&model, 80, 24);
    assert!(screen.contains("after L-a3f20, L-a3f2c"), "{screen}");
    select(&mut domain, &mut model, ids[1]);
    apply_intent(&mut domain, &mut model, BoardIntent::OpenAfterPicker, None).expect("open");
    let labels = picker_labels(&model);
    assert_eq!(labels, ["✓ L-a3f20 · pending", "✓ L-a3f2c · pending"]);
}

/// Whether the task is here without a number, or did not even come yet.
#[test]
fn a_prerequisite_without_a_number_is_pending_wherever_it_shows() {
    let temp = Temp::new("after-pending", &["builder"]);
    let (mut domain, mut model, ids) = board(&temp, &["first", "second"]);
    let unarrived = uuid::Uuid::parse_str("a3f20000-0000-4000-8000-000000000001").expect("id");
    domain.leave_numbers_to_home();
    let origin = crate::domain::ProvenanceOrigin::Manual;
    let made = domain.create("made here", None, TaskScope::Global, origin, None);
    let here = made.expect("task");
    domain.assign_numbers_for_persistence();
    for id in [unarrived, here] {
        domain.add_after_id(ids[1], id).expect("link");
    }
    let ready = domain.set_status(ids[1], HumanStatus::Ready);
    ready.expect("ready");
    let names: Vec<String> = [unarrived, here]
        .map(|id| {
            let known = domain.get(id).and_then(|task| task.name());
            let all = domain.tasks().iter().map(|task| task.id);
            let name = known.map(|name| name.to_string());
            name.unwrap_or_else(|| crate::domain::local_handle(id, all).to_string())
        })
        .into();
    let task = domain.get(ids[1]).expect("task");
    let now = std::time::SystemTime::now();
    let line = crate::ui::render::status_line(task, domain.tasks(), now);
    let expected = format!("after {} (pending), {} (pending)", names[0], names[1]);
    assert_eq!(line, Some(expected.clone()));

    model.sync_from_domain(&domain);
    let (screen, _) = board_screen(&model, 80, 24);
    let row = format!("after {}, {}", names[0], names[1]);
    assert!(screen.contains(&row), "{screen}");
    select(&mut domain, &mut model, ids[1]);
    apply_intent(&mut domain, &mut model, BoardIntent::PeekDetail, None).expect("peek");
    let (screen, _) = board_screen(&model, 80, 24);
    let peek = format!("after {} · pending, {} · pending", names[0], names[1]);
    assert!(screen.contains(&peek), "{screen}");
}

/// Home gives a number to a task while the picker is open that links or unlinks it.
#[test]
fn a_task_numbered_under_the_open_picker_is_the_one_that_was_picked() {
    use crate::ui::capture::CaptureField;
    let unpin = [BoardIntent::ListPickerNext, BoardIntent::AfterPickerPin];
    let pin = [
        BoardIntent::ListPickerQueryInsertText("dig".to_string()),
        BoardIntent::AfterPickerPin,
    ];
    let repin = [&unpin[..], &pin[..]].concat();
    // Whether the task runs after "dig" already, what is done in the picker, and what is left.
    let cases = [
        (true, &unpin[..], &[1][..]),
        (true, &[], &[1, 4]),
        (true, &repin, &[1, 4]),
        (false, &pin, &[1, 4]),
    ];
    for (linked, keys, expected) in cases {
        for on_the_page in [false, true] {
            let case = format!("linked: {linked}, on the page: {on_the_page}, {keys:?}");
            let temp = Temp::new("after-numbered", &["builder"]);
            let (mut domain, mut model, ids) = board(&temp, &["first", "second", "third"]);
            domain.set_after(ids[1], &[1]).expect("after");
            domain.leave_numbers_to_home();
            let scope = domain.get(ids[1]).expect("task").scope.clone();
            let origin = crate::domain::ProvenanceOrigin::Manual;
            let made = domain.create("dig", None, scope, origin, None);
            let dig = made.expect("task");
            domain.assign_numbers_for_persistence();
            if linked {
                domain.add_after_id(ids[1], dig).expect("link");
            }
            model.sync_from_domain(&domain);
            select(&mut domain, &mut model, ids[1]);
            let mut opened = vec![BoardIntent::OpenAfterPicker];
            if on_the_page {
                let page = [
                    BoardIntent::OpenTaskPage,
                    BoardIntent::BeginEditTitle,
                    BoardIntent::FocusFormField(CaptureField::After),
                ];
                opened.splice(0..0, page);
            }
            for intent in opened.iter().chain(keys) {
                apply_intent(&mut domain, &mut model, intent.clone(), None).expect("intent");
            }

            // A copy that is read again gives out numbers, as Home does.
            let copy = serde_json::to_string(&domain).expect("a copy");
            domain = serde_json::from_str(&copy).expect("a copy");
            domain.assign_numbers_for_persistence();
            assert_eq!(number_of(&domain, dig), 4, "{case}");
            model.sync_from_domain(&domain);

            let mut closed = vec![BoardIntent::ConfirmListPicker];
            closed.extend(on_the_page.then_some(BoardIntent::ConfirmEdit));
            for intent in closed {
                apply_intent(&mut domain, &mut model, intent, None).expect("intent");
            }
            let task = domain.get(ids[1]).expect("task");
            assert_eq!(task.after, expected, "{case}: {:?}", model.message());
            assert!(task.after_ids.is_empty(), "{case}: {:?}", task.after_ids);
        }
    }
}

/// The draft of the page names a task by its id, and Home numbers it before the picker opens.
#[test]
fn a_draft_link_numbered_since_shows_once_and_is_unpinned() {
    use crate::ui::capture::CaptureField;
    let temp = Temp::new("after-draft-numbered", &["builder"]);
    let (mut domain, mut model, ids) = board(&temp, &["first", "second"]);
    domain.leave_numbers_to_home();
    let scope = domain.get(ids[1]).expect("task").scope.clone();
    let origin = crate::domain::ProvenanceOrigin::Manual;
    let made = domain.create("dig", None, scope, origin, None);
    let dig = made.expect("task");
    domain.assign_numbers_for_persistence();
    model.sync_from_domain(&domain);
    select(&mut domain, &mut model, ids[1]);
    for intent in [
        BoardIntent::OpenTaskPage,
        BoardIntent::BeginEditTitle,
        BoardIntent::FocusFormField(CaptureField::After),
        BoardIntent::OpenAfterPicker,
        BoardIntent::ListPickerQueryInsertText("dig".to_string()),
        BoardIntent::AfterPickerPin,
        BoardIntent::ConfirmListPicker,
    ] {
        apply_intent(&mut domain, &mut model, intent, None).expect("intent");
    }
    let copy = serde_json::to_string(&domain).expect("a copy");
    domain = serde_json::from_str(&copy).expect("a copy");
    domain.assign_numbers_for_persistence();
    assert_eq!(number_of(&domain, dig), 3);
    model.sync_from_domain(&domain);

    for intent in [
        BoardIntent::OpenAfterPicker,
        BoardIntent::ListPickerQueryInsertText("dig".to_string()),
    ] {
        apply_intent(&mut domain, &mut model, intent, None).expect("intent");
    }
    assert_eq!(picker_labels(&model), ["✓ T3 dig"]);
    for intent in [
        BoardIntent::AfterPickerPin,
        BoardIntent::ConfirmListPicker,
        BoardIntent::ConfirmEdit,
    ] {
        apply_intent(&mut domain, &mut model, intent, None).expect("intent");
    }
    let task = domain.get(ids[1]).expect("task");
    assert_eq!((&task.after[..], &task.after_ids[..]), (&[][..], &[][..]));
}

/// A deleted task that a link names by its id stays named so, and the draft still takes others.
#[test]
fn a_deleted_prerequisite_named_by_its_id_does_not_stop_the_picker_of_a_draft() {
    use crate::ui::capture::CaptureField;
    let temp = Temp::new("after-deleted-id", &["builder"]);
    let (mut domain, mut model, ids) = board(&temp, &["first", "second"]);
    domain.leave_numbers_to_home();
    let scope = domain.get(ids[1]).expect("task").scope.clone();
    let origin = crate::domain::ProvenanceOrigin::Manual;
    let made = domain.create("dig", None, scope, origin, None);
    let dig = made.expect("task");
    domain.soft_delete(dig).expect("delete");
    domain.add_after_id(ids[1], dig).expect("link");
    let copy = serde_json::to_string(&domain).expect("a copy");
    domain = serde_json::from_str(&copy).expect("a copy");
    domain.assign_numbers_for_persistence();
    assert_eq!(number_of(&domain, dig), 3);
    model.sync_from_domain(&domain);
    select(&mut domain, &mut model, ids[1]);
    for intent in [
        BoardIntent::OpenTaskPage,
        BoardIntent::BeginEditTitle,
        BoardIntent::FocusFormField(CaptureField::After),
        BoardIntent::OpenAfterPicker,
        BoardIntent::ListPickerQueryInsertText("first".to_string()),
        BoardIntent::AfterPickerPin,
        BoardIntent::ConfirmListPicker,
    ] {
        apply_intent(&mut domain, &mut model, intent, None).expect("intent");
    }
    let refusal = model.message();
    assert_eq!(
        model.input_mode(),
        BoardInputMode::SelectAfter,
        "{refusal:?}"
    );
    apply_intent(&mut domain, &mut model, BoardIntent::ConfirmEdit, None).expect("intent");
    let task = domain.get(ids[1]).expect("task");
    let links = (&task.after[..], &task.after_ids[..]);
    assert_eq!(links, (&[1][..], &[dig][..]), "{:?}", model.message());
}

#[test]
fn a_waiting_row_shows_after_and_its_peek_shows_status_and_before() {
    let temp = Temp::new("after-row", &["builder"]);
    let (mut domain, mut model, ids) = board(&temp, &["first", "second"]);
    link(
        &temp,
        &mut domain,
        &mut model,
        ids[1],
        &[ids[0]],
        HumanStatus::Ready,
    );
    let first = number_of(&domain, ids[0]);
    let (screen, _) = board_screen(&model, 80, 24);
    assert!(screen.contains(&format!("after T{first}")), "{screen}");
    select(&mut domain, &mut model, ids[1]);
    apply_intent(&mut domain, &mut model, BoardIntent::PeekDetail, None).expect("peek");
    let (screen, _) = board_screen(&model, 80, 24);
    assert!(
        screen.contains(&format!("after T{first} · open")),
        "{screen}"
    );
    domain.set_status(ids[0], HumanStatus::Done).expect("done");
    model.sync_from_domain(&domain);
    let (screen, _) = board_screen(&model, 80, 24);
    assert!(
        !screen
            .lines()
            .any(|line| line.contains("second") && line.contains("after T")),
        "gone once every prerequisite is done: {screen}"
    );
}
