use super::*;

/// The reply box's unblock is a status change like any other: one `ctrl+u` puts the task
/// back to blocked with its block, reply and all (#173 finding 4).
#[test]
fn undo_after_reply_and_unblock_reopens_the_block_with_its_reply() {
    let temp = Temp::new("reply-undo", &["builder"]);
    let (mut domain, mut model, ids) = board(&temp, &["mine"]);
    reply_on_blocked(&temp, &mut domain, &mut model, ids[0], "postgres");
    let mut host = fake_host(&temp);
    handle(
        &temp,
        &mut domain,
        &mut model,
        BoardIntent::ReplySaveUnblock,
        &mut host,
    );
    assert_eq!(
        temp.store
            .load()
            .expect("reload")
            .get(ids[0])
            .expect("task")
            .status,
        HumanStatus::Ready
    );
    handle(&temp, &mut domain, &mut model, BoardIntent::Undo, &mut host);
    let saved = temp.store.load().expect("reload");
    let task = saved.get(ids[0]).expect("task");
    assert_eq!(task.status, HumanStatus::Blocked);
    assert!(task.block.is_some(), "the block is open again");
    assert_eq!(last_reply(&saved, ids[0]).as_deref(), Some("postgres"));
}

/// An undo that never takes a task out of started claims no running agent, even with a
/// dispatch record still uncleaned (review K2): done or ready from review, then undo.
#[test]
fn undo_from_review_back_to_review_claims_no_running_agent() {
    let temp = Temp::new("undo-review-no-agent", &["builder"]);
    let (mut domain, mut model, ids) = board(&temp, &["reviewed"]);
    dispatched_before(&temp, &mut domain, &mut model, ids[0], HumanStatus::Review);
    let mut host = fake_host(&temp);
    let number = domain
        .get(ids[0])
        .and_then(|task| task.number)
        .expect("number");

    domain.complete(ids[0]).expect("done without cleanup");
    temp.store.reload_merge_save(&mut domain).expect("save");
    model.sync_from_domain(&domain);
    handle(&temp, &mut domain, &mut model, BoardIntent::Undo, &mut host);
    assert_eq!(
        model.message(),
        Some(format!("done undone · T{number} back to review").as_str())
    );

    domain
        .change_status(&[ids[0]], HumanStatus::Ready, false)
        .expect("ready");
    temp.store.reload_merge_save(&mut domain).expect("save");
    model.sync_from_domain(&domain);
    handle(&temp, &mut domain, &mut model, BoardIntent::Undo, &mut host);
    assert_eq!(
        model.message(),
        Some(format!("status undone · T{number} back to review").as_str())
    );
}

/// A reply-box unblock with the agent still running is a plain start: undo restores
/// blocked and launches nothing.
#[test]
fn undo_after_reply_and_unblock_with_a_running_agent_goes_back_to_blocked() {
    let temp = Temp::new("reply-running-undo", &["builder"]);
    let (mut domain, mut model, ids) = board(&temp, &["agent waits"]);
    dispatched_before(&temp, &mut domain, &mut model, ids[0], HumanStatus::Started);
    reply_on_blocked(&temp, &mut domain, &mut model, ids[0], "postgres");
    let mut host = fake_host(&temp);
    agent_running(&domain, &mut host, ids[0]);
    handle(
        &temp,
        &mut domain,
        &mut model,
        BoardIntent::ReplySaveUnblock,
        &mut host,
    );
    assert_eq!(
        temp.store
            .load()
            .expect("reload")
            .get(ids[0])
            .expect("task")
            .status,
        HumanStatus::Started
    );
    handle(&temp, &mut domain, &mut model, BoardIntent::Undo, &mut host);
    let saved = temp.store.load().expect("reload");
    assert_eq!(
        saved.get(ids[0]).expect("task").status,
        HumanStatus::Blocked
    );
    assert_eq!(host.ran, 0, "undo launches nothing");
    assert_eq!(
        model.message(),
        Some("status undone · T1 back to blocked · @builder kept running")
    );
}

#[test]
fn reply_and_unblock_on_an_assigned_task_saves_the_reply_then_dispatches() {
    let temp = Temp::new("reply-dispatch", &["builder"]);
    let (mut domain, mut model, ids) = board(&temp, &["send after answer"]);
    domain
        .assign(ids[0], Some("builder".into()))
        .expect("assign");
    temp.store.reload_merge_save(&mut domain).expect("save");
    reply_on_blocked(&temp, &mut domain, &mut model, ids[0], "postgres");
    let mut host = fake_host(&temp);
    handle(
        &temp,
        &mut domain,
        &mut model,
        BoardIntent::ReplySaveUnblock,
        &mut host,
    );
    assert_eq!(host.ran, 1, "one launch");
    assert_eq!(
        host.replies_on_disk_at_launch,
        ["postgres"],
        "the reply was saved before the launch began"
    );
    assert!(host.prompts.is_empty(), "a fresh launch reads past_blocks");
    let saved = temp.store.load().expect("reload");
    let task = saved.get(ids[0]).expect("task");
    assert_eq!(task.status, HumanStatus::Started);
    assert!(task.dispatch.is_some());
    assert!(task.block.is_none(), "the start closed the block");
    assert_eq!(last_reply(&saved, ids[0]).as_deref(), Some("postgres"));
}

#[test]
fn reply_and_unblock_with_a_failed_launch_keeps_the_reply_and_the_block() {
    let temp = Temp::new("reply-fails", &["builder"]);
    let (mut domain, mut model, ids) = board(&temp, &["launch fails"]);
    domain
        .assign(ids[0], Some("builder".into()))
        .expect("assign");
    temp.store.reload_merge_save(&mut domain).expect("save");
    reply_on_blocked(&temp, &mut domain, &mut model, ids[0], "postgres");
    let mut host = fake_host(&temp);
    host.fail_launch = Some("herdr is down".into());
    handle(
        &temp,
        &mut domain,
        &mut model,
        BoardIntent::ReplySaveUnblock,
        &mut host,
    );
    assert_eq!(model.message(), Some("herdr is down"));
    let saved = temp.store.load().expect("reload");
    let task = saved.get(ids[0]).expect("task");
    assert_eq!(task.status, HumanStatus::Blocked);
    assert!(task.dispatch.is_none());
    assert_eq!(last_reply(&saved, ids[0]).as_deref(), Some("postgres"));
}

#[test]
fn reply_and_unblock_with_a_running_agent_starts_without_a_launch() {
    let temp = Temp::new("reply-running", &["builder"]);
    let (mut domain, mut model, ids) = board(&temp, &["agent waits"]);
    dispatched_before(&temp, &mut domain, &mut model, ids[0], HumanStatus::Started);
    reply_on_blocked(&temp, &mut domain, &mut model, ids[0], "postgres");
    let mut host = fake_host(&temp);
    let tag = agent_running(&domain, &mut host, ids[0]);
    handle(
        &temp,
        &mut domain,
        &mut model,
        BoardIntent::ReplySaveUnblock,
        &mut host,
    );
    assert_eq!(host.ran, 0);
    assert_eq!(model.dispatch_prompt(), None);
    assert_eq!(
        host.prompts,
        [("w0:p1".to_string(), format!("{tag} postgres"))],
        "the reply went to the recorded workspace's agent once"
    );
    assert_eq!(
        host.root_queries,
        ["w0"],
        "the recorded workspace was asked"
    );
    assert_eq!(
        host.disk_at_prompt,
        [(HumanStatus::Started, Some("postgres".to_string()))],
        "the reply and the start were durable before the prompt"
    );
    assert_eq!(model.message(), Some("started · reply sent to @builder"));
}

/// `ctrl+s` on an empty box only unblocks, and tells the agent so with the bare tag.
#[test]
fn an_empty_reply_box_unblocks_and_sends_the_bare_tag() {
    let temp = Temp::new("reply-empty", &["builder"]);
    let (mut domain, mut model, ids) = board(&temp, &["agent waits"]);
    dispatched_before(&temp, &mut domain, &mut model, ids[0], HumanStatus::Started);
    reply_on_blocked(&temp, &mut domain, &mut model, ids[0], "");
    let mut host = fake_host(&temp);
    let tag = agent_running(&domain, &mut host, ids[0]);
    handle(
        &temp,
        &mut domain,
        &mut model,
        BoardIntent::ReplySaveUnblock,
        &mut host,
    );
    assert_eq!(host.prompts, [("w0:p1".to_string(), tag)]);
    let saved = temp.store.load().expect("reload");
    let task = saved.get(ids[0]).expect("task");
    assert_eq!(task.status, HumanStatus::Started);
    assert!(task.past_blocks.last().expect("closed").replies.is_empty());
    assert_eq!(model.reply_draft(), None, "the box closed on landing");
}

/// Each send carries only the reply that action stored: an earlier answer is never sent
/// again, even with no agent reply in between.
#[test]
fn two_sends_in_a_row_never_repeat_a_reply() {
    let temp = Temp::new("reply-twice", &["builder"]);
    let (mut domain, mut model, ids) = board(&temp, &["agent asks twice"]);
    dispatched_before(&temp, &mut domain, &mut model, ids[0], HumanStatus::Started);
    reply_on_blocked(&temp, &mut domain, &mut model, ids[0], "use postgres");
    let mut host = fake_host(&temp);
    let tag = agent_running(&domain, &mut host, ids[0]);
    handle(
        &temp,
        &mut domain,
        &mut model,
        BoardIntent::ReplySaveUnblock,
        &mut host,
    );
    // Blocked again; the owner's earlier reply sits on the closed block and a new one
    // is typed with a line break.
    reply_on_blocked(
        &temp,
        &mut domain,
        &mut model,
        ids[0],
        "add an index\n\"quoted\" too",
    );
    handle(
        &temp,
        &mut domain,
        &mut model,
        BoardIntent::ReplySaveUnblock,
        &mut host,
    );
    let texts: Vec<&str> = host.prompts.iter().map(|(_, text)| text.as_str()).collect();
    assert_eq!(
        texts,
        [
            format!("{tag} use postgres"),
            format!("{tag} add an index\n\"quoted\" too")
        ]
    );
}

/// The agent waits on a permission prompt, Herdr fails, Herdr cannot list the panes, or
/// cannot say who runs: the task stays started, the reply stays on the task, and nothing
/// is tried twice.
#[test]
fn a_refused_or_failed_delivery_keeps_the_task_started() {
    use crate::dispatch::PromptError;
    // (agent, root pane fails, prompt error, sends, message)
    let cases = [
        (
            Some(true),
            false,
            Some(PromptError::AgentBlocked),
            1,
            "started · @builder is waiting on a prompt; reply kept on the task",
        ),
        (
            Some(true),
            false,
            Some(PromptError::Failed("herdr: boom".into())),
            1,
            "started · could not reach @builder; reply kept on the task",
        ),
        (
            None,
            false,
            None,
            0,
            "started · could not reach @builder; reply kept on the task",
        ),
        (
            Some(true),
            true,
            None,
            0,
            "started · could not reach @builder; reply kept on the task",
        ),
    ];
    for (agent, root_failed, error, sends, message) in cases {
        let temp = Temp::new("reply-delivery-fails", &["builder"]);
        let (mut domain, mut model, ids) = board(&temp, &["agent busy"]);
        dispatched_before(&temp, &mut domain, &mut model, ids[0], HumanStatus::Started);
        reply_on_blocked(&temp, &mut domain, &mut model, ids[0], "postgres");
        let mut host = fake_host(&temp);
        agent_running(&domain, &mut host, ids[0]);
        host.agent = agent;
        host.root_failed = root_failed;
        host.prompt_error = error;
        handle(
            &temp,
            &mut domain,
            &mut model,
            BoardIntent::ReplySaveUnblock,
            &mut host,
        );
        assert_eq!(host.prompts.len(), sends, "{message}");
        assert_eq!(host.ran, 0, "never relaunches");
        assert_eq!(model.dispatch_prompt(), None);
        assert_eq!(model.message(), Some(message));
        let saved = temp.store.load().expect("reload");
        assert_eq!(
            saved.get(ids[0]).expect("task").status,
            HumanStatus::Started
        );
        assert_eq!(last_reply(&saved, ids[0]).as_deref(), Some("postgres"));
    }
}

/// Another agent in the recorded pane, an unnamed one (naming failed), or a pane that
/// changes hands between the check and the send: nothing is sent, and the start stays.
#[test]
fn a_reply_never_reaches_an_agent_tsk_did_not_dispatch() {
    let not_in_pane =
        "started · reply not sent: @builder is not in its pane; reply kept on the task";
    for case in ["other", "unnamed", "swapped"] {
        let temp = Temp::new("reply-wrong-agent", &["builder"]);
        let (mut domain, mut model, ids) = board(&temp, &["pane reused"]);
        dispatched_before(&temp, &mut domain, &mut model, ids[0], HumanStatus::Started);
        reply_on_blocked(&temp, &mut domain, &mut model, ids[0], "secret");
        let mut host = fake_host(&temp);
        let number = domain.get(ids[0]).and_then(|task| task.number).expect("n");
        let expected = crate::dispatch::agent_name(number, "builder");
        host.agent = Some(true);
        match case {
            "other" => {
                host.names.insert("w0:p1".into(), "reviewer".into());
            }
            "unnamed" => {}
            _ => {
                host.next_names = [Some(expected.clone()), Some("t99-other".into())].into();
            }
        }
        handle(
            &temp,
            &mut domain,
            &mut model,
            BoardIntent::ReplySaveUnblock,
            &mut host,
        );
        assert!(host.prompts.is_empty(), "{case}: nothing sent");
        assert!(
            host.agent_queries.iter().all(|pane| pane == "w0:p1"),
            "{case}: only the recorded pane was asked"
        );
        assert_eq!(model.message(), Some(not_in_pane), "{case}");
        assert_eq!(model.dispatch_prompt(), None, "{case}: the start stays");
        let saved = temp.store.load().expect("reload");
        assert_eq!(
            saved.get(ids[0]).expect("task").status,
            HumanStatus::Started,
            "{case}"
        );
    }
}

/// A Herdr server restart left the dispatched agent unnamed in its labelled pane: the
/// board's unblock and send-back name it again and deliver; a pane labelled for another
/// assignee gets nothing.
#[test]
fn the_board_delivers_to_an_agent_a_herdr_restart_left_unnamed_and_only_that_one() {
    for (unblock, assignee) in [
        (true, "builder"),
        (false, "builder"),
        (true, "reviewer"),
        (false, "reviewer"),
    ] {
        let temp = Temp::new("reply-restarted", &["builder"]);
        let (mut domain, mut model, ids) = board(&temp, &["herdr restarted"]);
        dispatched_before(&temp, &mut domain, &mut model, ids[0], HumanStatus::Started);
        // A real worktree directory, for the cwd check to resolve.
        let worktree = temp.dir.join("worktree");
        std::fs::create_dir_all(&worktree).expect("worktree");
        let mut record = domain
            .get(ids[0])
            .and_then(|t| t.dispatch.clone())
            .expect("rec");
        record.worktree = worktree.to_string_lossy().into_owned();
        domain
            .record_dispatch_with_status(ids[0], record, false)
            .expect("record");
        temp.store.reload_merge_save(&mut domain).expect("save");
        let intent = if unblock {
            reply_on_blocked(&temp, &mut domain, &mut model, ids[0], "postgres");
            BoardIntent::ReplySaveUnblock
        } else {
            in_review_with_a_failed_check(&temp, &mut domain, &mut model, ids[0]);
            saved_entries(&temp, &mut domain, &mut model, ids[0], &["fix the peak"]);
            BoardIntent::SetStatus(HumanStatus::Started)
        };
        let number = domain.get(ids[0]).and_then(|task| task.number).expect("n");
        let mut host = fake_host(&temp);
        host.agent = Some(true);
        host.anchors.insert(
            "w0:p1".into(),
            crate::dispatch::PaneAnchor {
                label: Some(crate::dispatch::agent_name(number, assignee)),
                cwd: Some(worktree.to_string_lossy().into_owned()),
            },
        );
        handle(&temp, &mut domain, &mut model, intent, &mut host);
        let case = format!("unblock {unblock}, label for {assignee}");
        let message = model.message().expect("status row");
        if assignee == "builder" {
            let ours = crate::dispatch::agent_name(number, "builder");
            assert_eq!(host.renames, [("w0:p1".to_string(), ours)], "{case}");
            assert_eq!(host.prompts.len(), 1, "{case}");
            assert!(message.contains(" sent to @builder"), "{case}: {message}");
        } else {
            assert!(host.renames.is_empty(), "{case}");
            assert!(host.prompts.is_empty(), "{case}");
            assert!(
                message.contains("@builder is not in its pane"),
                "{case}: {message}"
            );
        }
        let saved = temp.store.load().expect("reload");
        assert_eq!(
            saved.get(ids[0]).expect("task").status,
            HumanStatus::Started,
            "{case}"
        );
    }
}

/// Outside Herdr a dispatched task still starts, and the status row says the reply did
/// not go anywhere.
#[test]
fn a_reply_outside_herdr_starts_and_says_it_was_not_sent() {
    let temp = Temp::new("reply-outside-herdr", &["builder"]);
    let (mut domain, mut model, ids) = board(&temp, &["plain terminal"]);
    dispatched_before(&temp, &mut domain, &mut model, ids[0], HumanStatus::Started);
    reply_on_blocked(&temp, &mut domain, &mut model, ids[0], "postgres");
    let mut host = fake_host(&temp);
    agent_running(&domain, &mut host, ids[0]);
    let mut recovery = SaveRecovery::new();
    handle_board_intent_with_host(
        &temp.store,
        &mut domain,
        &mut model,
        BoardIntent::ReplySaveUnblock,
        &mut recovery,
        false,
        HostKind::Standalone,
        &mut host,
        &mut |_| {},
    )
    .expect("intent");
    assert!(host.prompts.is_empty());
    assert!(host.root_queries.is_empty(), "Herdr is never asked");
    assert_eq!(
        model.message(),
        Some("started · reply not sent: outside Herdr or Rex")
    );
    let saved = temp.store.load().expect("reload");
    assert_eq!(
        saved.get(ids[0]).expect("task").status,
        HumanStatus::Started
    );
}

/// Shift+Enter stores the reply only: nothing is sent, even to a running agent.
#[test]
fn a_reply_saved_without_unblocking_sends_nothing() {
    let temp = Temp::new("reply-save-only", &["builder"]);
    let (mut domain, mut model, ids) = board(&temp, &["agent waits"]);
    dispatched_before(&temp, &mut domain, &mut model, ids[0], HumanStatus::Started);
    reply_on_blocked(&temp, &mut domain, &mut model, ids[0], "postgres");
    let mut host = fake_host(&temp);
    agent_running(&domain, &mut host, ids[0]);
    handle(
        &temp,
        &mut domain,
        &mut model,
        BoardIntent::ReplySave,
        &mut host,
    );
    assert!(host.prompts.is_empty());
    let saved = temp.store.load().expect("reload");
    assert_eq!(
        saved.get(ids[0]).expect("task").status,
        HumanStatus::Blocked
    );
    assert_eq!(last_reply(&saved, ids[0]).as_deref(), Some("postgres"));
}

#[test]
fn reply_and_unblock_with_the_agent_gone_saves_the_reply_and_asks() {
    let temp = Temp::new("reply-gone", &["builder"]);
    let (mut domain, mut model, ids) = board(&temp, &["agent left"]);
    dispatched_before(&temp, &mut domain, &mut model, ids[0], HumanStatus::Started);
    reply_on_blocked(&temp, &mut domain, &mut model, ids[0], "postgres");
    let mut host = fake_host(&temp);
    host.agent = Some(false);
    handle(
        &temp,
        &mut domain,
        &mut model,
        BoardIntent::ReplySaveUnblock,
        &mut host,
    );
    assert!(model
        .dispatch_prompt()
        .is_some_and(|prompt| prompt.relaunch.is_some()));
    assert_eq!(host.ran, 0);
    assert!(host.prompts.is_empty(), "a gone agent gets nothing");
    let saved = temp.store.load().expect("reload");
    assert_eq!(
        saved.get(ids[0]).expect("task").status,
        HumanStatus::Blocked
    );
    assert_eq!(last_reply(&saved, ids[0]).as_deref(), Some("postgres"));
    handle(
        &temp,
        &mut domain,
        &mut model,
        BoardIntent::ConfirmDispatch,
        &mut host,
    );
    assert_eq!(host.ran, 1);
    let saved = temp.store.load().expect("reload");
    assert_eq!(
        saved.get(ids[0]).expect("task").status,
        HumanStatus::Started
    );
}

#[test]
fn ctrl_s_on_the_task_page_dispatches_the_page_task() {
    let temp = Temp::new("page-start", &["builder"]);
    let (mut domain, mut model, ids) = board(&temp, &["other", "on the page"]);
    domain
        .assign(ids[1], Some("builder".into()))
        .expect("assign");
    temp.store.reload_merge_save(&mut domain).expect("save");
    model.sync_from_domain(&domain);
    select(&mut domain, &mut model, ids[1]);
    apply_intent(&mut domain, &mut model, BoardIntent::OpenTaskPage, None).expect("page");
    assert_eq!(model.input_mode(), BoardInputMode::TaskPage);
    let mut host = fake_host(&temp);
    let intent = key(&model, KeyCode::Char('s'), KeyModifiers::CONTROL);
    handle(&temp, &mut domain, &mut model, intent, &mut host);
    assert_eq!(host.ran, 1);
    let saved = temp.store.load().expect("reload");
    assert!(saved.get(ids[1]).expect("task").dispatch.is_some());
    assert!(saved.get(ids[0]).expect("task").dispatch.is_none());
}

/// F-9: a refresh that drops the invoked task never starts the cursor's new task.
#[test]
fn a_start_whose_target_was_archived_elsewhere_starts_nothing() {
    let temp = Temp::new("start-target-gone", &["builder"]);
    let (mut domain, mut model, ids) = assigned_board(&temp, &["archived elsewhere", "next"]);
    select(&mut domain, &mut model, ids[0]);
    elsewhere(&temp, |other| {
        other.archive_task(ids[0]).expect("archive");
    });
    let mut host = fake_host(&temp);
    let intent = ctrl_s(&model);
    handle(&temp, &mut domain, &mut model, intent, &mut host);
    assert_eq!(model.message(), Some(super::START_TARGET_CHANGED));
    let saved = temp.store.load().expect("reload");
    assert_eq!(saved.get(ids[1]).expect("task").status, HumanStatus::Open);
    assert_eq!(saved.get(ids[0]).expect("task").status, HumanStatus::Open);
    assert_eq!(host.ran, 0);
}

/// F-12: an assignment made elsewhere launches, though this board has not refreshed.
#[test]
fn a_start_on_a_task_assigned_elsewhere_launches() {
    let temp = Temp::new("start-assigned-elsewhere", &["builder"]);
    let (mut domain, mut model, ids) = board(&temp, &["assigned by the cli"]);
    select(&mut domain, &mut model, ids[0]);
    elsewhere(&temp, |other| {
        other
            .assign(ids[0], Some("builder".into()))
            .expect("assign");
    });
    let mut host = fake_host(&temp);
    let intent = ctrl_s(&model);
    handle(&temp, &mut domain, &mut model, intent, &mut host);
    assert_eq!(host.ran, 1);
    let saved = temp.store.load().expect("reload");
    assert!(saved.get(ids[0]).expect("task").dispatch.is_some());
}

#[test]
fn a_reply_on_a_task_assigned_elsewhere_dispatches() {
    let temp = Temp::new("reply-assigned-elsewhere", &["builder"]);
    let (mut domain, mut model, ids) = board(&temp, &["assigned by the cli"]);
    reply_on_blocked(&temp, &mut domain, &mut model, ids[0], "postgres");
    elsewhere(&temp, |other| {
        other
            .assign(ids[0], Some("builder".into()))
            .expect("assign");
    });
    let mut host = fake_host(&temp);
    handle(
        &temp,
        &mut domain,
        &mut model,
        BoardIntent::ReplySaveUnblock,
        &mut host,
    );
    assert_eq!(host.ran, 1);
    assert_eq!(host.replies_on_disk_at_launch, ["postgres"]);
    let saved = temp.store.load().expect("reload");
    assert_eq!(
        saved.get(ids[0]).expect("task").status,
        HumanStatus::Started
    );
}

/// F-3/F-4/F-8: only Herdr's `workspace_not_found` means gone; any other root-pane failure
/// is a plain start, and an explicit relaunch refuses instead of opening a second workspace.
#[test]
fn a_failed_root_pane_query_is_a_plain_start_and_never_reopens() {
    let temp = Temp::new("root-failed", &["builder"]);
    let (mut domain, mut model, ids) = board(&temp, &["herdr is busy"]);
    dispatched_before(&temp, &mut domain, &mut model, ids[0], HumanStatus::Ready);
    select(&mut domain, &mut model, ids[0]);
    let mut host = fake_host(&temp);
    host.root_failed = true;
    host.agent = Some(false);
    let intent = ctrl_s(&model);
    handle(&temp, &mut domain, &mut model, intent, &mut host);
    assert_eq!(model.dispatch_prompt(), None, "no relaunch card");
    assert_eq!(
        domain.get(ids[0]).expect("task").status,
        HumanStatus::Started
    );

    handle(
        &temp,
        &mut domain,
        &mut model,
        BoardIntent::DispatchAgain,
        &mut host,
    );
    assert_eq!(model.message(), Some("could not run herdr"));
    assert_eq!((host.reopened, host.ran, host.launched), (0, 0, 0));
}

/// F-16: outside Herdr a dispatched task's start is plain; nothing is asked or launched.
#[test]
fn a_dispatched_start_outside_herdr_is_plain() {
    let temp = Temp::new("dispatched-no-herdr", &["builder"]);
    let (mut domain, mut model, ids) = board(&temp, &["no herdr"]);
    dispatched_before(&temp, &mut domain, &mut model, ids[0], HumanStatus::Ready);
    select(&mut domain, &mut model, ids[0]);
    let mut host = fake_host(&temp);
    host.agent = Some(false);
    host.workspace_gone = true;
    let mut recovery = SaveRecovery::new();
    let intent = ctrl_s(&model);
    handle_board_intent_with_host(
        &temp.store,
        &mut domain,
        &mut model,
        intent,
        &mut recovery,
        false,
        HostKind::Standalone,
        &mut host,
        &mut |_| {},
    )
    .expect("start");
    assert_eq!(model.dispatch_prompt(), None);
    assert_eq!(host.ran, 0);
    let saved = temp.store.load().expect("reload");
    assert_eq!(
        saved.get(ids[0]).expect("task").status,
        HumanStatus::Started
    );
}

/// F-19: palette start on an assigned, never-dispatched done task is a plain correction.
#[test]
fn an_assigned_done_task_starts_without_a_launch() {
    let temp = Temp::new("done-start", &["builder"]);
    let (mut domain, mut model, ids) = assigned_board(&temp, &["finished"]);
    domain.complete(ids[0]).expect("done");
    temp.store.reload_merge_save(&mut domain).expect("save");
    model.sync_from_domain(&domain);
    apply_intent(&mut domain, &mut model, BoardIntent::ToggleDoneDrawer, None).expect("drawer");
    select(&mut domain, &mut model, ids[0]);
    let mut host = fake_host(&temp);
    handle(
        &temp,
        &mut domain,
        &mut model,
        BoardIntent::SetStatus(HumanStatus::Started),
        &mut host,
    );
    assert_eq!(host.ran, 0);
    assert_eq!(model.dispatch_prompt(), None);
    let saved = temp.store.load().expect("reload");
    let task = saved.get(ids[0]).expect("task");
    assert_eq!(task.status, HumanStatus::Started);
    assert!(task.dispatch.is_none());
}

/// F-11: the relaunch card's `n` rechecks the task; one finished meanwhile stays done.
#[test]
fn n_on_the_relaunch_card_leaves_a_task_finished_meanwhile() {
    let temp = Temp::new("relaunch-n-done", &["builder"]);
    let (mut domain, mut model, ids) = board(&temp, &["finished meanwhile"]);
    dispatched_before(&temp, &mut domain, &mut model, ids[0], HumanStatus::Ready);
    select(&mut domain, &mut model, ids[0]);
    let mut host = fake_host(&temp);
    host.agent = Some(false);
    let intent = ctrl_s(&model);
    handle(&temp, &mut domain, &mut model, intent, &mut host);
    assert!(model.dispatch_prompt().is_some());
    elsewhere(&temp, |other| other.complete(ids[0]).expect("done"));
    handle(
        &temp,
        &mut domain,
        &mut model,
        BoardIntent::StartWithoutRelaunch,
        &mut host,
    );
    let saved = temp.store.load().expect("reload");
    assert_eq!(saved.get(ids[0]).expect("task").status, HumanStatus::Done);
}

/// F-18 and F-1/F-6: a failed reply save launches nothing and keeps the box; Retry saves
/// the reply and then dispatches; Cancel drops the start.
#[cfg(unix)]
#[test]
fn a_failed_reply_save_launches_nothing_and_retry_resumes_the_start() {
    use std::os::unix::fs::PermissionsExt;
    for retry in [true, false] {
        let temp = Temp::new("reply-save-fails", &["builder"]);
        let (mut domain, mut model, ids) = assigned_board(&temp, &["answer then go"]);
        reply_on_blocked(&temp, &mut domain, &mut model, ids[0], "postgres");
        let mut host = fake_host(&temp);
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
            .expect("intent");
        };
        std::fs::set_permissions(&temp.dir, std::fs::Permissions::from_mode(0o555))
            .expect("lock the state dir");
        step(
            &mut domain,
            &mut model,
            &mut recovery,
            &mut host,
            BoardIntent::ReplySaveUnblock,
        );
        std::fs::set_permissions(&temp.dir, std::fs::Permissions::from_mode(0o700))
            .expect("unlock");
        assert!(recovery.is_pending(), "the save failed into recovery");
        assert_eq!(host.ran, 0, "nothing launches before the reply is saved");
        assert_eq!(model.reply_draft(), Some("postgres"));

        let answer = if retry {
            BoardIntent::RetrySave
        } else {
            BoardIntent::CancelSave
        };
        step(&mut domain, &mut model, &mut recovery, &mut host, answer);
        assert!(!recovery.is_pending());
        assert_eq!(model.pending_reply_start, None);
        let saved = temp.store.load().expect("reload");
        let task = saved.get(ids[0]).expect("task");
        if retry {
            assert_eq!(host.ran, 1, "retry resumed the start");
            assert_eq!(host.replies_on_disk_at_launch, ["postgres"]);
            assert_eq!(task.status, HumanStatus::Started);
        } else {
            assert_eq!(host.ran, 0, "cancel dropped the start");
            assert_eq!(task.status, HumanStatus::Blocked);
        }
    }
}

/// The store stops reading between the saved reply and the start it asked for: the board says
/// the reply is saved, never that nothing changed, and starts nothing.
#[cfg(unix)]
#[test]
fn a_store_lost_after_the_reply_saved_says_which_half_happened() {
    use std::os::unix::fs::PermissionsExt;
    let temp = Temp::new("reply-then-torn", &["builder"]);
    let (mut domain, mut model, ids) = board(&temp, &["agent waits"]);
    dispatched_before(&temp, &mut domain, &mut model, ids[0], HumanStatus::Started);
    reply_on_blocked(&temp, &mut domain, &mut model, ids[0], "postgres");
    let mut host = fake_host(&temp);
    host.agent = Some(false);
    let mut recovery = SaveRecovery::new();
    let mut step = |host: &mut FakeHost, model: &mut BoardModel, intent: BoardIntent| {
        handle_board_intent_with_host(
            &temp.store,
            &mut domain,
            model,
            intent,
            &mut recovery,
            false,
            HostKind::Herdr,
            host,
            &mut |_| {},
        )
        .expect("intent");
        recovery.is_pending()
    };
    // The first save fails, so the start waits for Retry and asks the host after its save.
    let lock = |mode| {
        std::fs::set_permissions(&temp.dir, std::fs::Permissions::from_mode(mode)).expect("chmod");
    };
    lock(0o555);
    assert!(step(&mut host, &mut model, BoardIntent::ReplySaveUnblock));
    lock(0o700);
    host.agent = Some(true);
    host.tear_store_at_query = true;
    assert!(!step(&mut host, &mut model, BoardIntent::RetrySave));
    assert!(
        !host.tear_store_at_query,
        "the host was asked after the save"
    );
    assert_eq!(
        model.message(),
        Some("reply saved · not started: can't read the task store")
    );
    assert_eq!(host.ran, 0);
    assert!(host.prompts.is_empty());
    let task = domain.get(ids[0]).expect("task");
    assert_eq!(task.status, HumanStatus::Blocked, "not started");
    let block = task.block.as_ref().expect("still blocked");
    assert_eq!(block.replies.last().expect("reply").text, "postgres");
}

/// A failed reply save to a running agent sends nothing; Retry sends it exactly once,
/// after the save, and Cancel never.
#[cfg(unix)]
#[test]
fn a_failed_reply_save_sends_nothing_until_retry_saves_it() {
    for retry in [true, false] {
        let temp = Temp::new("reply-deliver-recovery", &["builder"]);
        let (mut domain, mut model, ids) = board(&temp, &["agent waits"]);
        dispatched_before(&temp, &mut domain, &mut model, ids[0], HumanStatus::Started);
        reply_on_blocked(&temp, &mut domain, &mut model, ids[0], "postgres");
        let mut host = fake_host(&temp);
        let tag = agent_running(&domain, &mut host, ids[0]);
        let mut recovery = SaveRecovery::new();
        failing_step(
            &temp,
            &mut domain,
            &mut model,
            &mut recovery,
            &mut host,
            BoardIntent::ReplySaveUnblock,
        );
        assert!(host.prompts.is_empty(), "nothing before the save lands");
        let answer = if retry {
            BoardIntent::RetrySave
        } else {
            BoardIntent::CancelSave
        };
        recovering_step(
            &temp,
            &mut domain,
            &mut model,
            &mut recovery,
            &mut host,
            answer,
        );
        assert!(!recovery.is_pending());
        // A later save must not send again.
        recovering_step(
            &temp,
            &mut domain,
            &mut model,
            &mut recovery,
            &mut host,
            BoardIntent::SelectNext,
        );
        assert_eq!(model.pending_reply_delivery, None);
        let saved = temp.store.load().expect("reload");
        let task = saved.get(ids[0]).expect("task");
        if retry {
            assert_eq!(
                host.prompts,
                [("w0:p1".to_string(), format!("{tag} postgres"))]
            );
            assert_eq!(
                host.disk_at_prompt,
                [(HumanStatus::Started, Some("postgres".to_string()))]
            );
            assert_eq!(task.status, HumanStatus::Started);
        } else {
            assert!(host.prompts.is_empty(), "cancel sent nothing");
            assert_eq!(task.status, HumanStatus::Blocked);
        }
    }
}

/// `ctrl+b` or palette set status ready/started on a blocked task whose save fails sends
/// nothing; Retry sends the block's replies exactly once, after the save, and Cancel never.
#[cfg(unix)]
#[test]
fn an_unblock_outside_the_box_whose_save_fails_delivers_on_retry_only() {
    for intent in [
        BoardIntent::ToggleBlock,
        BoardIntent::SetStatus(HumanStatus::Ready),
        BoardIntent::SetStatus(HumanStatus::Started),
    ] {
        for retry in [true, false] {
            let temp = Temp::new("closing-recovery", &["builder"]);
            let (mut domain, mut model, ids) = board(&temp, &["agent asks"]);
            dispatched_before(&temp, &mut domain, &mut model, ids[0], HumanStatus::Started);
            blocked_row(&temp, &mut domain, &mut model, ids[0]);
            saved_entries(&temp, &mut domain, &mut model, ids[0], &["use postgres"]);
            select(&mut domain, &mut model, ids[0]);
            let mut host = fake_host(&temp);
            let tag = agent_running(&domain, &mut host, ids[0]);
            let mut recovery = SaveRecovery::new();
            failing_step(
                &temp,
                &mut domain,
                &mut model,
                &mut recovery,
                &mut host,
                intent.clone(),
            );
            assert!(
                host.prompts.is_empty(),
                "{intent:?}: nothing before the save"
            );
            let answer = if retry {
                BoardIntent::RetrySave
            } else {
                BoardIntent::CancelSave
            };
            recovering_step(
                &temp,
                &mut domain,
                &mut model,
                &mut recovery,
                &mut host,
                answer,
            );
            assert!(!recovery.is_pending());
            // A later save must not send again.
            recovering_step(
                &temp,
                &mut domain,
                &mut model,
                &mut recovery,
                &mut host,
                BoardIntent::SelectNext,
            );
            assert!(model.pending_closing.is_empty(), "{intent:?}");
            let status = temp
                .store
                .load()
                .expect("reload")
                .get(ids[0])
                .expect("task")
                .status;
            if retry {
                assert_eq!(
                    host.prompts,
                    [("w0:p1".to_string(), format!("{tag} use postgres"))],
                    "{intent:?}"
                );
                let expected = if intent == BoardIntent::SetStatus(HumanStatus::Started) {
                    HumanStatus::Started
                } else {
                    HumanStatus::Ready
                };
                assert_eq!(status, expected, "{intent:?}");
            } else {
                assert!(host.prompts.is_empty(), "{intent:?}: cancel sent nothing");
                assert_eq!(status, HumanStatus::Blocked, "{intent:?}");
            }
        }
    }
}

/// A marked start through the bulk card whose save fails sends nothing; Retry sends each
/// closed record once, Cancel never.
#[cfg(unix)]
#[test]
fn a_marked_start_whose_save_fails_delivers_on_retry_only() {
    for retry in [true, false] {
        let temp = Temp::new("closing-bulk-recovery", &["builder"]);
        let (mut domain, mut model, ids) = board(&temp, &["in review", "never launched"]);
        dispatched_in(
            &temp,
            &mut domain,
            &mut model,
            ids[0],
            HumanStatus::Started,
            "w5",
        );
        in_review_with_a_failed_check(&temp, &mut domain, &mut model, ids[0]);
        saved_entries(&temp, &mut domain, &mut model, ids[0], &["fix the peak"]);
        domain
            .assign(ids[1], Some("builder".into()))
            .expect("assign");
        temp.store.reload_merge_save(&mut domain).expect("save");
        model.sync_from_domain(&domain);
        let mut host = fake_host(&temp);
        agent_running_in(&domain, &mut host, ids[0], "w5");
        apply_intent(&mut domain, &mut model, BoardIntent::ToggleMarkMode, None).expect("mark");
        for id in &ids {
            select(&mut domain, &mut model, *id);
            apply_intent(&mut domain, &mut model, BoardIntent::MarkToggle, None).expect("mark");
        }
        let mut recovery = SaveRecovery::new();
        recovering_step(
            &temp,
            &mut domain,
            &mut model,
            &mut recovery,
            &mut host,
            BoardIntent::SetStatus(HumanStatus::Started),
        );
        assert!(model.dispatch_prompt().is_some(), "bulk card");
        failing_step(
            &temp,
            &mut domain,
            &mut model,
            &mut recovery,
            &mut host,
            BoardIntent::ConfirmDispatch,
        );
        assert!(host.prompts.is_empty(), "nothing before the save");
        let answer = if retry {
            BoardIntent::RetrySave
        } else {
            BoardIntent::CancelSave
        };
        recovering_step(
            &temp,
            &mut domain,
            &mut model,
            &mut recovery,
            &mut host,
            answer,
        );
        assert!(!recovery.is_pending());
        assert!(model.pending_closing.is_empty());
        if retry {
            assert_eq!(
                host.prompts,
                [(
                    "w5:p1".to_string(),
                    "[tsk T1 sent back] fix the peak Failed checks: no flicker".to_string()
                )]
            );
        } else {
            assert!(host.prompts.is_empty(), "cancel sent nothing");
        }
    }
}

/// The agent looked gone at `ctrl+s` (Herdr's detection lagged) and the save failed; on
/// Retry it is found running: the resumed start sends the reply exactly once.
#[cfg(unix)]
#[test]
fn a_resumed_start_delivers_to_an_agent_found_on_retry() {
    let temp = Temp::new("reply-resumed", &["builder"]);
    let (mut domain, mut model, ids) = board(&temp, &["detection lags"]);
    dispatched_before(&temp, &mut domain, &mut model, ids[0], HumanStatus::Started);
    reply_on_blocked(&temp, &mut domain, &mut model, ids[0], "postgres");
    let mut host = fake_host(&temp);
    let tag = agent_running(&domain, &mut host, ids[0]);
    host.agent = Some(false);
    let mut recovery = SaveRecovery::new();
    failing_step(
        &temp,
        &mut domain,
        &mut model,
        &mut recovery,
        &mut host,
        BoardIntent::ReplySaveUnblock,
    );
    assert!(model.pending_reply_start.is_some());
    assert!(host.prompts.is_empty());
    host.agent = Some(true);
    recovering_step(
        &temp,
        &mut domain,
        &mut model,
        &mut recovery,
        &mut host,
        BoardIntent::RetrySave,
    );
    recovering_step(
        &temp,
        &mut domain,
        &mut model,
        &mut recovery,
        &mut host,
        BoardIntent::SelectNext,
    );
    assert_eq!(host.ran, 0, "no launch");
    assert_eq!(model.dispatch_prompt(), None);
    assert_eq!(
        host.prompts,
        [("w0:p1".to_string(), format!("{tag} postgres"))]
    );
    assert_eq!(
        host.disk_at_prompt,
        [(HumanStatus::Started, Some("postgres".to_string()))]
    );
    assert_eq!(model.message(), Some("started · reply sent to @builder"));
}

/// The dispatch record changed (a relaunch elsewhere) while the save waited on Retry:
/// the old workspace's pane, now someone else's, is never asked or sent to. The changed
/// task refuses the held save, and Cancel drops the delivery.
#[cfg(unix)]
#[test]
fn a_dispatch_record_changed_before_retry_sends_nothing_to_the_old_pane() {
    let temp = Temp::new("reply-record-moved", &["builder"]);
    let (mut domain, mut model, ids) = board(&temp, &["relaunched meanwhile"]);
    dispatched_before(&temp, &mut domain, &mut model, ids[0], HumanStatus::Started);
    reply_on_blocked(&temp, &mut domain, &mut model, ids[0], "postgres");
    let mut host = fake_host(&temp);
    agent_running(&domain, &mut host, ids[0]);
    let mut recovery = SaveRecovery::new();
    failing_step(
        &temp,
        &mut domain,
        &mut model,
        &mut recovery,
        &mut host,
        BoardIntent::ReplySaveUnblock,
    );
    elsewhere(&temp, |other| {
        let mut record = other
            .get(ids[0])
            .and_then(|task| task.dispatch.clone())
            .expect("record");
        record.session = "w5".into();
        other.record_dispatch(ids[0], record).expect("relaunch");
    });
    let name = host.names.remove("w0:p1").expect("old agent");
    host.names.insert("w0:p1".into(), "someone-else".into());
    host.names.insert("w5:p1".into(), name);
    host.root_queries.clear();
    host.agent_queries.clear();
    for answer in [BoardIntent::RetrySave, BoardIntent::CancelSave] {
        recovering_step(
            &temp,
            &mut domain,
            &mut model,
            &mut recovery,
            &mut host,
            answer,
        );
    }
    assert!(!recovery.is_pending());
    assert!(host.prompts.is_empty(), "nothing sent anywhere");
    assert!(
        !host.root_queries.iter().any(|workspace| workspace == "w0")
            && !host.agent_queries.iter().any(|pane| pane == "w0:p1"),
        "the old record was never used: {:?} {:?}",
        host.root_queries,
        host.agent_queries
    );
    assert_eq!(model.pending_reply_delivery, None);
}

#[test]
fn ctrl_g_no_longer_dispatches() {
    let temp = Temp::new("no-ctrl-g", &["builder"]);
    let (_, model, _) = board(&temp, &["assigned"]);
    assert_eq!(
        map_key(
            model.input_mode(),
            KeyEvent::new(KeyCode::Char('g'), KeyModifiers::CONTROL)
        ),
        None
    );
}

#[test]
fn ctrl_s_on_an_unassigned_task_only_starts() {
    let temp = Temp::new("start-unassigned", &["builder"]);
    let (mut domain, mut model, ids) = board(&temp, &["do it myself"]);
    select(&mut domain, &mut model, ids[0]);
    let mut host = fake_host(&temp);
    let intent = ctrl_s(&model);
    handle(&temp, &mut domain, &mut model, intent, &mut host);
    let saved = temp.store.load().expect("reload");
    let task = saved.get(ids[0]).expect("task");
    assert_eq!(task.status, HumanStatus::Started);
    assert!(task.dispatch.is_none());
    assert_eq!((host.launched, host.ran), (0, 0), "nothing launched");
}

#[test]
fn ctrl_s_on_an_assigned_task_dispatches_it() {
    let temp = Temp::new("start-assigned", &["builder"]);
    let (mut domain, mut model, ids) = board(&temp, &["send it"]);
    domain
        .assign(ids[0], Some("builder".into()))
        .expect("assign");
    temp.store.reload_merge_save(&mut domain).expect("save");
    model.sync_from_domain(&domain);
    select(&mut domain, &mut model, ids[0]);
    let mut host = fake_host(&temp);
    let mut names = Vec::new();
    let mut recovery = SaveRecovery::new();
    let intent = ctrl_s(&model);
    handle_board_intent_with_host(
        &temp.store,
        &mut domain,
        &mut model,
        intent,
        &mut recovery,
        false,
        HostKind::Herdr,
        &mut host,
        &mut |naming| names.push(naming.name),
    )
    .expect("start");
    assert_eq!((host.launched, host.ran), (1, 1), "one launch");
    let number = domain
        .get(ids[0])
        .and_then(|task| task.number)
        .expect("number");
    assert_eq!(names, [format!("t{number}-builder")]);
    let saved = temp.store.load().expect("reload");
    let task = saved.get(ids[0]).expect("task");
    assert_eq!(task.status, HumanStatus::Started);
    assert!(
        task.dispatch.is_some(),
        "the record is saved with the start"
    );
    assert_eq!(
        model.message().map(str::to_string),
        Some(format!("dispatched T{number} to @builder"))
    );
    assert_no_launch_noted(&temp);
}

/// The agent runs, its record could not be saved, and Cancel gave the save up. The next start
/// records that agent instead of launching a second one.
#[test]
fn a_start_after_a_cancelled_launch_save_records_the_running_agent() {
    let temp = Temp::new("start-cancelled", &["builder"]);
    let (mut domain, mut model, ids) = board(&temp, &["sent once"]);
    domain
        .assign(ids[0], Some("builder".into()))
        .expect("assign");
    temp.store.reload_merge_save(&mut domain).expect("save");
    model.sync_from_domain(&domain);
    select(&mut domain, &mut model, ids[0]);
    let mut host = fake_host(&temp);
    host.fail_save_at_launch = Some(temp.store.clone());
    let mut recovery = SaveRecovery::new();
    let mut step =
        |domain: &mut DomainState, model: &mut BoardModel, host: &mut FakeHost, intent| {
            handle_board_intent_with_host(
                &temp.store,
                domain,
                model,
                intent,
                &mut recovery,
                false,
                HostKind::Herdr,
                host,
                &mut |_| {},
            )
            .expect("step");
            // The board loop's next pass.
            land_bulk_dispatch_with_host(&temp.store, domain, model, &mut recovery, &mut |_| {})
                .expect("land");
        };
    let intent = ctrl_s(&model);
    step(&mut domain, &mut model, &mut host, intent);
    step(&mut domain, &mut model, &mut host, BoardIntent::CancelSave);
    let saved = temp.store.load().expect("reload");
    assert_eq!(saved.get(ids[0]).expect("task").dispatch, None);
    assert_eq!(host.ran, 1);

    let intent = ctrl_s(&model);
    step(&mut domain, &mut model, &mut host, intent);
    assert_eq!((host.launched, host.ran), (1, 1), "no second agent");
    let saved = temp.store.load().expect("reload");
    let task = saved.get(ids[0]).expect("task");
    assert!(task.dispatch.is_some(), "{:?}", model.message());
    assert_eq!(task.status, HumanStatus::Started);
    assert_no_launch_noted(&temp);
}

/// `tsk dispatch` launches the task in another terminal, which this board cannot see yet.
#[test]
fn a_start_refuses_while_another_process_launches_the_task() {
    let temp = Temp::new("start-claimed", &["builder"]);
    let (mut domain, mut model, ids) = board(&temp, &["sent twice"]);
    domain
        .assign(ids[0], Some("builder".into()))
        .expect("assign");
    temp.store.reload_merge_save(&mut domain).expect("save");
    model.sync_from_domain(&domain);
    select(&mut domain, &mut model, ids[0]);
    let mut host = fake_host(&temp);
    let (claim, _) = dispatch::LaunchClaim::take(temp.store.path(), ids[0]).expect("claim");
    let intent = ctrl_s(&model);
    handle(&temp, &mut domain, &mut model, intent, &mut host);
    assert_eq!((host.launched, host.ran), (0, 0));
    assert_eq!(
        model.message(),
        Some("already being dispatched, wait for that launch to finish")
    );
    let saved = temp.store.load().expect("reload");
    assert_eq!(status_of(&saved, ids[0]), HumanStatus::Open);
    drop(claim);
}

#[test]
fn a_failed_dispatch_leaves_the_task_unstarted_with_the_reason() {
    let temp = Temp::new("start-fails", &["builder"]);
    let (mut domain, mut model, ids) = board(&temp, &["will not launch"]);
    domain
        .assign(ids[0], Some("builder".into()))
        .expect("assign");
    temp.store.reload_merge_save(&mut domain).expect("save");
    domain
        .set_status(ids[0], HumanStatus::Ready)
        .expect("ready");
    temp.store.reload_merge_save(&mut domain).expect("save");
    model.sync_from_domain(&domain);
    select(&mut domain, &mut model, ids[0]);
    let mut host = fake_host(&temp);
    host.fail_launch = Some("herdr is down".into());
    let intent = ctrl_s(&model);
    handle(&temp, &mut domain, &mut model, intent, &mut host);
    assert_eq!(model.message(), Some("herdr is down"));
    let saved = temp.store.load().expect("reload");
    let task = saved.get(ids[0]).expect("task");
    assert_eq!(task.status, HumanStatus::Ready);
    assert!(task.dispatch.is_none());
    assert_no_launch_noted(&temp);
}

#[test]
fn ctrl_s_outside_herdr_starts_an_assigned_task_and_says_why() {
    let temp = Temp::new("start-no-herdr", &["builder"]);
    let (mut domain, mut model, ids) = board(&temp, &["needs herdr"]);
    domain
        .assign(ids[0], Some("builder".into()))
        .expect("assign");
    temp.store.reload_merge_save(&mut domain).expect("save");
    model.sync_from_domain(&domain);
    select(&mut domain, &mut model, ids[0]);
    let mut host = fake_host(&temp);
    let mut recovery = SaveRecovery::new();
    let intent = ctrl_s(&model);
    handle_board_intent_with_host(
        &temp.store,
        &mut domain,
        &mut model,
        intent,
        &mut recovery,
        false,
        HostKind::Standalone,
        &mut host,
        &mut |_| {},
    )
    .expect("start");
    assert_eq!(
        model.message(),
        Some("started · no launch: outside Herdr or Rex")
    );
    let saved = temp.store.load().expect("reload");
    let task = saved.get(ids[0]).expect("task");
    assert_eq!(task.status, HumanStatus::Started);
    assert!(task.dispatch.is_none());
    assert_eq!((host.ran, host.launched), (0, 0));
}

/// Outside Herdr a marked set starts plainly with no card and names what could not launch.
#[test]
fn a_marked_set_outside_herdr_starts_and_names_the_rows_that_could_not_launch() {
    let temp = Temp::new("set-no-herdr", &["builder"]);
    let (mut domain, mut model, ids) = board(&temp, &["assigned", "mine"]);
    domain
        .assign(ids[0], Some("builder".into()))
        .expect("assign");
    temp.store.reload_merge_save(&mut domain).expect("save");
    model.sync_from_domain(&domain);
    apply_intent(&mut domain, &mut model, BoardIntent::ToggleMarkMode, None).expect("mark");
    for id in &ids {
        select(&mut domain, &mut model, *id);
        apply_intent(&mut domain, &mut model, BoardIntent::MarkToggle, None).expect("mark");
    }
    let mut host = fake_host(&temp);
    let mut recovery = SaveRecovery::new();
    handle_board_intent_with_host(
        &temp.store,
        &mut domain,
        &mut model,
        BoardIntent::PrimaryVerb,
        &mut recovery,
        false,
        HostKind::Standalone,
        &mut host,
        &mut |_| {},
    )
    .expect("start");
    assert_eq!(model.dispatch_prompt(), None);
    let number = domain
        .get(ids[0])
        .and_then(|task| task.number)
        .expect("number");
    assert_eq!(
        model.message().map(str::to_string),
        Some(format!(
            "started · no launch: outside Herdr or Rex (T{number})"
        ))
    );
    let saved = temp.store.load().expect("reload");
    for id in &ids {
        assert_eq!(saved.get(*id).expect("task").status, HumanStatus::Started);
    }
    assert_eq!(host.ran, 0);
}

/// The reply box outside Herdr unblocks an assigned task to started and says why.
#[test]
fn reply_and_unblock_outside_herdr_starts_and_says_why() {
    let temp = Temp::new("reply-no-herdr", &["builder"]);
    let (mut domain, mut model, ids) = assigned_board(&temp, &["answer"]);
    reply_on_blocked(&temp, &mut domain, &mut model, ids[0], "postgres");
    let mut host = fake_host(&temp);
    let mut recovery = SaveRecovery::new();
    handle_board_intent_with_host(
        &temp.store,
        &mut domain,
        &mut model,
        BoardIntent::ReplySaveUnblock,
        &mut recovery,
        false,
        HostKind::Standalone,
        &mut host,
        &mut |_| {},
    )
    .expect("reply");
    assert_eq!(
        model.message(),
        Some("started · no launch: outside Herdr or Rex")
    );
    let saved = temp.store.load().expect("reload");
    assert_eq!(
        saved.get(ids[0]).expect("task").status,
        HumanStatus::Started
    );
    assert_eq!(last_reply(&saved, ids[0]).as_deref(), Some("postgres"));
    assert_eq!(host.ran, 0);
}

/// On the desk tab, the palette start on a set with a project launch lists an assigned
/// desk task under start only with why it cannot launch, and starts it on `y`.
#[test]
fn a_desk_task_in_a_launching_set_is_start_only_with_the_reason() {
    let temp = Temp::new("set-desk", &["builder"]);
    let mut domain = DomainState::new();
    let project = domain
        .create_assigned(
            "project review",
            None,
            TaskScope::Project {
                path: PROJECT.into(),
            },
            ProvenanceOrigin::Manual,
            None,
            Some("builder".into()),
        )
        .expect("project task");
    let desk = domain
        .create_assigned(
            "desk errand",
            None,
            TaskScope::Global,
            ProvenanceOrigin::Manual,
            None,
            Some("builder".into()),
        )
        .expect("desk task");
    temp.store.reload_merge_save(&mut domain).expect("save");
    domain
        .set_status(project, HumanStatus::Review)
        .expect("review");
    temp.store.reload_merge_save(&mut domain).expect("save");
    let mut model = BoardModel::from_domain(&domain, None);
    model.set_agent_profiles(&temp.profiles());
    apply_intent(&mut domain, &mut model, BoardIntent::ToggleMarkMode, None).expect("mark");
    for id in [project, desk] {
        select(&mut domain, &mut model, id);
        apply_intent(&mut domain, &mut model, BoardIntent::MarkToggle, None).expect("mark");
    }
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
    assert_eq!(prompt.no_launch, [(desk, dispatch::NO_LAUNCH_DESK)]);
    let painted = frame_text(&model, Rect::new(0, 0, 90, 30));
    assert!(
        painted.contains("started · no launch: desk task has no repository"),
        "{painted}"
    );
    handle(
        &temp,
        &mut domain,
        &mut model,
        BoardIntent::ConfirmDispatch,
        &mut host,
    );
    assert_eq!(host.ran, 1, "only the project task launches");
    let saved = temp.store.load().expect("reload");
    assert_eq!(saved.get(desk).expect("task").status, HumanStatus::Started);
    assert!(saved.get(desk).expect("task").dispatch.is_none());
    assert!(saved.get(project).expect("task").dispatch.is_some());
}

#[test]
fn ctrl_s_with_the_agent_still_running_is_a_plain_start() {
    let temp = Temp::new("start-running", &["builder"]);
    let (mut domain, mut model, ids) = board(&temp, &["agent still here"]);
    dispatched_before(&temp, &mut domain, &mut model, ids[0], HumanStatus::Ready);
    select(&mut domain, &mut model, ids[0]);
    for agent in [Some(true), None] {
        let mut host = fake_host(&temp);
        host.agent = agent;
        domain
            .set_status(ids[0], HumanStatus::Ready)
            .expect("ready");
        temp.store.reload_merge_save(&mut domain).expect("save");
        model.sync_from_domain(&domain);
        let intent = ctrl_s(&model);
        handle(&temp, &mut domain, &mut model, intent, &mut host);
        assert_eq!(
            domain.get(ids[0]).expect("task").status,
            HumanStatus::Started,
            "{agent:?}"
        );
        assert_eq!((host.launched, host.ran), (0, 0), "{agent:?}: no launch");
        assert_eq!(model.dispatch_prompt(), None, "{agent:?}: no card");
    }
}

#[test]
fn ctrl_s_with_the_agent_gone_asks_before_relaunching() {
    let temp = Temp::new("start-gone", &["builder"]);
    let (mut domain, mut model, ids) = board(&temp, &["agent left"]);
    dispatched_before(&temp, &mut domain, &mut model, ids[0], HumanStatus::Ready);
    select(&mut domain, &mut model, ids[0]);

    // Esc changes nothing.
    let mut host = fake_host(&temp);
    host.agent = Some(false);
    let intent = ctrl_s(&model);
    handle(&temp, &mut domain, &mut model, intent, &mut host);
    let prompt = model.dispatch_prompt().expect("relaunch card").clone();
    let relaunch = prompt.relaunch.expect("relaunch prompt");
    assert_eq!(relaunch.assignee, "builder");
    assert_eq!(model.input_mode(), BoardInputMode::DispatchConfirm);
    let esc = key(&model, KeyCode::Esc, KeyModifiers::NONE);
    handle(&temp, &mut domain, &mut model, esc, &mut host);
    assert_eq!(model.dispatch_prompt(), None);
    assert_eq!(domain.get(ids[0]).expect("task").status, HumanStatus::Ready);

    // `n` only starts.
    let intent = ctrl_s(&model);
    handle(&temp, &mut domain, &mut model, intent, &mut host);
    let n = key(&model, KeyCode::Char('n'), KeyModifiers::NONE);
    assert_eq!(n, BoardIntent::StartWithoutRelaunch);
    handle(&temp, &mut domain, &mut model, n, &mut host);
    assert_eq!(model.dispatch_prompt(), None);
    let saved = temp.store.load().expect("reload");
    assert_eq!(
        saved.get(ids[0]).expect("task").status,
        HumanStatus::Started
    );
    assert_eq!(host.ran, 0, "n never launches");

    // `y` relaunches in the recorded workspace.
    domain
        .set_status(ids[0], HumanStatus::Ready)
        .expect("ready");
    temp.store.reload_merge_save(&mut domain).expect("save");
    model.sync_from_domain(&domain);
    let intent = ctrl_s(&model);
    handle(&temp, &mut domain, &mut model, intent, &mut host);
    let y = key(&model, KeyCode::Char('y'), KeyModifiers::NONE);
    handle(&temp, &mut domain, &mut model, y, &mut host);
    assert_eq!(
        (host.launched, host.ran),
        (0, 1),
        "relaunched in the kept worktree"
    );
    let saved = temp.store.load().expect("reload");
    assert_eq!(
        saved.get(ids[0]).expect("task").status,
        HumanStatus::Started
    );
}

#[test]
fn a_gone_workspace_or_cleaned_record_counts_as_the_agent_gone() {
    let temp = Temp::new("start-workspace-gone", &["builder"]);
    let (mut domain, mut model, ids) = board(&temp, &["workspace closed"]);
    dispatched_before(&temp, &mut domain, &mut model, ids[0], HumanStatus::Review);
    select(&mut domain, &mut model, ids[0]);
    let mut host = fake_host(&temp);
    host.workspace_gone = true;
    host.agent = Some(true);
    // The palette's absolute status takes the same route as ctrl+s.
    handle(
        &temp,
        &mut domain,
        &mut model,
        BoardIntent::SetStatus(HumanStatus::Started),
        &mut host,
    );
    assert!(model
        .dispatch_prompt()
        .is_some_and(|prompt| prompt.relaunch.is_some()));
    assert_eq!(
        domain.get(ids[0]).expect("task").status,
        HumanStatus::Review
    );
    // `y` opens a new workspace on the kept worktree and launches there.
    handle(
        &temp,
        &mut domain,
        &mut model,
        BoardIntent::ConfirmDispatch,
        &mut host,
    );
    assert_eq!((host.reopened, host.ran, host.launched), (1, 1, 0));
    let saved = temp.store.load().expect("reload");
    let record = saved
        .get(ids[0])
        .and_then(|task| task.dispatch.clone())
        .expect("record");
    assert_eq!(record.session, "w2");
    assert_eq!(record.worktree, "/tmp/tsk-start-earlier");
    assert_eq!(record.branch, "tsk/earlier");
    assert_eq!(
        saved.get(ids[0]).expect("task").status,
        HumanStatus::Started
    );
    let mut domain = saved;
    domain
        .set_status(ids[0], HumanStatus::Review)
        .expect("review");
    temp.store.reload_merge_save(&mut domain).expect("save");

    domain
        .record_dispatch_cleaned(ids[0], crate::domain::CleanupOutcome::Removed)
        .expect("cleaned");
    temp.store.reload_merge_save(&mut domain).expect("save");
    model.sync_from_domain(&domain);
    host.workspace_gone = false;
    handle(
        &temp,
        &mut domain,
        &mut model,
        BoardIntent::SetStatus(HumanStatus::Started),
        &mut host,
    );
    assert!(model
        .dispatch_prompt()
        .is_some_and(|prompt| prompt.relaunch.is_some()));
}

#[test]
fn undo_after_a_start_that_dispatched_restores_the_status_and_keeps_the_agent() {
    let temp = Temp::new("start-undo", &["builder"]);
    let (mut domain, mut model, ids) = board(&temp, &["undo me"]);
    domain
        .assign(ids[0], Some("builder".into()))
        .expect("assign");
    temp.store.reload_merge_save(&mut domain).expect("save");
    domain
        .set_status(ids[0], HumanStatus::Ready)
        .expect("ready");
    temp.store.reload_merge_save(&mut domain).expect("save");
    model.sync_from_domain(&domain);
    select(&mut domain, &mut model, ids[0]);
    let mut host = fake_host(&temp);
    let intent = ctrl_s(&model);
    handle(&temp, &mut domain, &mut model, intent, &mut host);
    assert!(matches!(domain.last_undo(), Some(UndoEntry::Start { .. })));

    let undo = key(&model, KeyCode::Char('u'), KeyModifiers::CONTROL);
    handle(&temp, &mut domain, &mut model, undo, &mut host);
    let saved = temp.store.load().expect("reload");
    let task = saved.get(ids[0]).expect("task");
    assert_eq!(task.status, HumanStatus::Ready);
    assert!(
        task.dispatch.as_ref().is_some_and(|record| !record.cleaned),
        "the record and its worktree stay"
    );
    assert_eq!(
        model.message(),
        Some("start undone · T1 back to ready · @builder kept running")
    );
}

#[test]
fn undoing_a_dispatched_start_out_of_blocked_reopens_the_block() {
    // `ctrl+s` and the palette's set status: started take the same route out of blocked.
    for (name, intent) in [
        (
            "start-undo-blocked",
            BoardIntent::SetStatus(HumanStatus::Started),
        ),
        ("ctrl-s-undo-blocked", BoardIntent::PrimaryVerb),
    ] {
        let temp = Temp::new(name, &["builder"]);
        let (mut domain, mut model, ids) = board(&temp, &["blocked then started"]);
        domain
            .assign(ids[0], Some("builder".into()))
            .expect("assign");
        temp.store.reload_merge_save(&mut domain).expect("save");
        domain
            .block(
                ids[0],
                crate::domain::BlockDraft::from_input(
                    Some("which db?"),
                    None,
                    &[],
                    Default::default(),
                )
                .expect("draft"),
                crate::domain::OWNER,
            )
            .expect("block");
        temp.store.reload_merge_save(&mut domain).expect("save");
        model.sync_from_domain(&domain);
        select(&mut domain, &mut model, ids[0]);
        let mut host = fake_host(&temp);
        handle(&temp, &mut domain, &mut model, intent, &mut host);
        assert_eq!(
            domain.get(ids[0]).expect("task").status,
            HumanStatus::Started
        );
        assert!(domain.get(ids[0]).expect("task").block.is_none());
        assert!(
            domain.get(ids[0]).expect("task").dispatch.is_some(),
            "{name}: a never-dispatched assigned task dispatches"
        );
        handle(&temp, &mut domain, &mut model, BoardIntent::Undo, &mut host);
        let task = domain.get(ids[0]).expect("task");
        assert_eq!(task.status, HumanStatus::Blocked);
        assert_eq!(
            task.block.as_ref().and_then(|block| block.why.as_deref()),
            Some("which db?")
        );
    }
}

#[test]
fn at_opens_the_picker_and_enter_assigns_with_one_undo_entry() {
    let temp = Temp::new("at", &["builder", "reviewer"]);
    let (mut domain, mut model, ids) = board(&temp, &["pick an agent"]);
    select(&mut domain, &mut model, ids[0]);

    let open = key(&model, KeyCode::Char('@'), KeyModifiers::NONE);
    assert_eq!(open, BoardIntent::OpenAssigneePicker);
    apply_intent(&mut domain, &mut model, open, None).expect("open picker");
    assert_eq!(model.input_mode(), BoardInputMode::ListPicker);
    assert_eq!(model.list_picker_kind(), Some(ListPickerKind::Assignee));
    let labels: Vec<_> = model
        .visible_list_picker_options()
        .into_iter()
        .map(|(_, option)| option.label)
        .collect();
    assert_eq!(
        labels,
        ["@builder", "@reviewer", "@you", "type a name…", "none"]
    );
    assert_eq!(
        domain.get(ids[0]).expect("task").assignee,
        None,
        "nothing changes before Enter"
    );

    let down = key(&model, KeyCode::Down, KeyModifiers::NONE);
    apply_intent(&mut domain, &mut model, down, None).expect("move");
    let enter = key(&model, KeyCode::Enter, KeyModifiers::NONE);
    assert!(super::board_intent_may_persist(&model, &enter));
    let outcome = apply_intent(&mut domain, &mut model, enter, None).expect("assign");
    assert_eq!(outcome, crate::ui::board::IntentOutcome::Persist);
    assert_eq!(model.input_mode(), BoardInputMode::Normal);
    assert_eq!(
        domain.get(ids[0]).expect("task").assignee.as_deref(),
        Some("reviewer")
    );
    assert!(matches!(
        domain.last_undo(),
        Some(UndoEntry::Assign { id, previous: None, .. }) if *id == ids[0]
    ));

    // Reopening preselects the current assignee.
    apply_intent(
        &mut domain,
        &mut model,
        BoardIntent::OpenAssigneePicker,
        None,
    )
    .expect("reopen");
    assert_eq!(
        model
            .selected_list_picker_option()
            .map(|(_, option)| option.label),
        Some("@reviewer".to_string())
    );
}
