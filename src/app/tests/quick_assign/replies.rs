use super::*;

/// Unblocking with the reply box's `ctrl+s` sends every reply you left on the block,
/// oldest first: one saved earlier with `Shift+Enter`, then the box's. A deleted reply is
/// skipped and an edited one sends its current text.
#[test]
fn unblocking_sends_every_reply_of_the_block() {
    let temp = Temp::new("unblock-all-replies", &["builder"]);
    let (mut domain, mut model, ids) = board(&temp, &["agent asks"]);
    dispatched_before(&temp, &mut domain, &mut model, ids[0], HumanStatus::Started);
    blocked_row(&temp, &mut domain, &mut model, ids[0]);
    let first = domain
        .reply(ids[0], "mysql?", crate::domain::OWNER)
        .expect("reply");
    temp.store.reload_merge_save(&mut domain).expect("save");
    domain
        .edit_reply(ids[0], first, "sqlite?")
        .expect("edit reply");
    temp.store.reload_merge_save(&mut domain).expect("save");
    let dropped = domain
        .reply(ids[0], "never mind", crate::domain::OWNER)
        .expect("reply");
    temp.store.reload_merge_save(&mut domain).expect("save");
    domain.delete_reply(ids[0], dropped).expect("delete");
    temp.store.reload_merge_save(&mut domain).expect("save");
    model.sync_from_domain(&domain);
    let mut host = fake_host(&temp);
    agent_running(&domain, &mut host, ids[0]);
    apply_intent(&mut domain, &mut model, BoardIntent::BeginReply, None).expect("r");
    apply_intent(
        &mut domain,
        &mut model,
        BoardIntent::EditInsertText("postgres".into()),
        None,
    )
    .expect("type");
    let save = key(&model, KeyCode::Char('s'), KeyModifiers::CONTROL);
    assert_eq!(save, BoardIntent::ReplySaveUnblock);
    handle(&temp, &mut domain, &mut model, save, &mut host);
    assert_eq!(
        host.prompts,
        [(
            "w0:p1".to_string(),
            "[tsk T1 unblocked] 1. sqlite?\n2. postgres".to_string()
        )]
    );
    assert_eq!(
        model.message(),
        Some("started · 2 replies sent to @builder")
    );
}

/// `ctrl+b` saves the unblock and returns before its reply is sent: every host call of the
/// send runs on the delivery thread, and quit waits until it lands. The board loop's
/// background step posts the line.
#[test]
fn an_unblock_sends_its_reply_off_the_board_thread_and_quit_waits_for_it() {
    /// The delivery thread's host: the agent runs under `name` in each root pane.
    struct ReplyHost {
        name: String,
        prompts: std::sync::Arc<std::sync::Mutex<Vec<(String, String)>>>,
        release: std::sync::mpsc::Receiver<()>,
    }
    impl DispatchHost for ReplyHost {
        fn is_git_repo(&mut self, _: &Path) -> Result<bool, String> {
            unreachable!()
        }
        fn create_worktree(
            &mut self,
            _: &Path,
            _: &str,
            _: Option<&str>,
            _: &str,
        ) -> Result<CreatedWorktree, String> {
            unreachable!()
        }
        fn root_pane(&mut self, workspace: &str) -> Result<String, crate::dispatch::RootPaneError> {
            Ok(format!("{workspace}:p1"))
        }
        fn run_in_pane(&mut self, _: &str, _: &str) -> Result<(), String> {
            unreachable!()
        }
        fn pane_has_agent(&mut self, _: &str) -> Result<bool, String> {
            Ok(true)
        }
        fn pane_agent(&mut self, _: &str) -> Result<crate::dispatch::PaneAgent, String> {
            Ok(crate::dispatch::PaneAgent::Present {
                name: Some(self.name.clone()),
            })
        }
        fn prompt_agent(
            &mut self,
            pane: &str,
            text: &str,
        ) -> Result<(), crate::dispatch::PromptError> {
            self.prompts
                .lock()
                .expect("prompts")
                .push((pane.into(), text.into()));
            Ok(())
        }
        fn launcher_path(&self, workspace_id: &str) -> Result<PathBuf, String> {
            crate::dispatch::test_launcher_path(workspace_id)
        }
        fn write_launcher(&mut self, workspace_id: &str, _: &str) -> Result<PathBuf, String> {
            self.launcher_path(workspace_id)
        }
    }
    /// The board thread's host: any host call here fails the test.
    struct ThreadedHost {
        worker: Option<ReplyHost>,
    }
    impl DispatchHost for ThreadedHost {
        fn is_git_repo(&mut self, _: &Path) -> Result<bool, String> {
            panic!("no git call on the board thread")
        }
        fn create_worktree(
            &mut self,
            _: &Path,
            _: &str,
            _: Option<&str>,
            _: &str,
        ) -> Result<CreatedWorktree, String> {
            unreachable!()
        }
        fn root_pane(&mut self, _: &str) -> Result<String, crate::dispatch::RootPaneError> {
            panic!("no agent lookup on the board thread")
        }
        fn run_in_pane(&mut self, _: &str, _: &str) -> Result<(), String> {
            panic!("nothing typed on the board thread")
        }
        fn pane_agent(&mut self, _: &str) -> Result<crate::dispatch::PaneAgent, String> {
            panic!("no agent lookup on the board thread")
        }
        fn begin_replies(
            &mut self,
            jobs: Vec<crate::dispatch::ReplyJob>,
        ) -> crate::dispatch::ReplyBatch {
            let mut host = self.worker.take().expect("one delivery");
            let batch = crate::dispatch::ReplyBatch::new(jobs.len());
            let landing = batch.clone();
            std::thread::spawn(move || {
                host.release.recv().expect("released");
                for job in &jobs {
                    landing.land(crate::dispatch::run_reply_job(job, &mut host));
                }
            });
            batch
        }
        fn launcher_path(&self, workspace_id: &str) -> Result<PathBuf, String> {
            crate::dispatch::test_launcher_path(workspace_id)
        }
        fn write_launcher(&mut self, workspace_id: &str, _: &str) -> Result<PathBuf, String> {
            self.launcher_path(workspace_id)
        }
    }

    let temp = Temp::new("unblock-reply-thread", &["builder"]);
    let (mut domain, mut model, ids) = board(&temp, &["agent asks"]);
    dispatched_before(&temp, &mut domain, &mut model, ids[0], HumanStatus::Started);
    blocked_row(&temp, &mut domain, &mut model, ids[0]);
    domain
        .reply(ids[0], "use postgres", crate::domain::OWNER)
        .expect("reply");
    temp.store.reload_merge_save(&mut domain).expect("save");
    model.sync_from_domain(&domain);
    let number = domain
        .get(ids[0])
        .and_then(|task| task.number)
        .expect("number");
    let prompts = std::sync::Arc::default();
    let (release, held) = std::sync::mpsc::channel();
    let mut host = ThreadedHost {
        worker: Some(ReplyHost {
            name: crate::dispatch::agent_name(number, "builder"),
            prompts: std::sync::Arc::clone(&prompts),
            release: held,
        }),
    };
    let mut recovery = SaveRecovery::new();
    let mut run = |domain: &mut DomainState,
                   model: &mut BoardModel,
                   intent: BoardIntent,
                   host: &mut ThreadedHost| {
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
        .expect("board intent")
    };
    let unblock = key(&model, KeyCode::Char('b'), KeyModifiers::CONTROL);
    run(&mut domain, &mut model, unblock, &mut host);
    let saved = temp.store.load().expect("reload");
    assert_eq!(saved.get(ids[0]).expect("task").status, HumanStatus::Ready);
    assert!(model.replies_running(), "ctrl+b returned before the send");
    assert!(prompts.lock().expect("prompts").is_empty());

    assert!(!run(&mut domain, &mut model, BoardIntent::Quit, &mut host));
    assert_eq!(
        model.message(),
        Some("a reply is still being sent · quit when it finishes")
    );

    release.send(()).expect("release");
    let mut recovery = SaveRecovery::new();
    let deadline = std::time::Instant::now() + std::time::Duration::from_secs(10);
    while model.replies_running() {
        assert!(
            std::time::Instant::now() < deadline,
            "the reply never landed"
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
        std::thread::sleep(std::time::Duration::from_millis(5));
    }
    assert_eq!(
        *prompts.lock().expect("prompts"),
        [(
            "w0:p1".to_string(),
            format!("[tsk T{number} unblocked] use postgres")
        )]
    );
    assert_eq!(model.message(), Some("ready · reply sent to @builder"));
}

/// `ctrl+b` returns a blocked task to ready and sends its running agent the block's
/// replies, saved earlier with `Shift+Enter`. A block with no reply of yours sends nothing.
#[test]
fn ctrl_b_unblock_sends_the_blocks_replies() {
    for replied in [true, false] {
        let temp = Temp::new("ctrl-b-unblock-replies", &["builder"]);
        let (mut domain, mut model, ids) = board(&temp, &["agent asks"]);
        dispatched_before(&temp, &mut domain, &mut model, ids[0], HumanStatus::Started);
        blocked_row(&temp, &mut domain, &mut model, ids[0]);
        if replied {
            domain
                .reply(ids[0], "use postgres", crate::domain::OWNER)
                .expect("reply");
            temp.store.reload_merge_save(&mut domain).expect("save");
            model.sync_from_domain(&domain);
        }
        let mut host = fake_host(&temp);
        agent_running(&domain, &mut host, ids[0]);
        let unblock = key(&model, KeyCode::Char('b'), KeyModifiers::CONTROL);
        assert_eq!(unblock, BoardIntent::ToggleBlock);
        handle(&temp, &mut domain, &mut model, unblock, &mut host);
        let saved = temp.store.load().expect("reload");
        assert_eq!(saved.get(ids[0]).expect("task").status, HumanStatus::Ready);
        if replied {
            assert_eq!(
                host.prompts,
                [(
                    "w0:p1".to_string(),
                    "[tsk T1 unblocked] use postgres".to_string()
                )]
            );
            assert_eq!(model.message(), Some("ready · reply sent to @builder"));
        } else {
            assert_eq!(host.prompts, [], "nothing to send");
        }
    }
}

/// `ctrl+s` on a blocked task starts it: the block closes as an unblock in one save, and
/// one `ctrl+u` puts the task back to blocked with that block open again.
#[test]
fn ctrl_s_starts_a_blocked_task_and_one_undo_restores_the_block() {
    let temp = Temp::new("ctrl-s-blocked", &["builder"]);
    let (mut domain, mut model, ids) = board(&temp, &["waits on me"]);
    blocked_row(&temp, &mut domain, &mut model, ids[0]);
    let mut host = fake_host(&temp);
    let intent = ctrl_s(&model);
    handle(&temp, &mut domain, &mut model, intent, &mut host);
    let saved = temp.store.load().expect("reload");
    let task = saved.get(ids[0]).expect("task");
    assert_eq!(task.status, HumanStatus::Started);
    assert!(task.block.is_none(), "the block closed");
    assert_eq!(task.past_blocks.len(), 1);
    handle(&temp, &mut domain, &mut model, BoardIntent::Undo, &mut host);
    let saved = temp.store.load().expect("reload");
    let task = saved.get(ids[0]).expect("task");
    assert_eq!(task.status, HumanStatus::Blocked);
    assert_eq!(
        task.block.as_ref().and_then(|block| block.why.as_deref()),
        Some("which db?")
    );
}

/// A marked set's blocked tasks start with the rest, and one `ctrl+u` reverses them all.
#[test]
fn ctrl_s_on_a_marked_set_starts_its_blocked_tasks_too() {
    let temp = Temp::new("ctrl-s-blocked-set", &["builder"]);
    let (mut domain, mut model, ids) = board(&temp, &["blocked one", "open one"]);
    blocked_row(&temp, &mut domain, &mut model, ids[0]);
    apply_intent(&mut domain, &mut model, BoardIntent::ToggleMarkMode, None).expect("mark mode");
    // Newest row first: `blocked_row` just clicked the first, and a second click opens it.
    for id in ids.iter().rev() {
        select(&mut domain, &mut model, *id);
        apply_intent(&mut domain, &mut model, BoardIntent::MarkToggle, None).expect("mark");
    }
    let mut host = fake_host(&temp);
    let intent = ctrl_s(&model);
    handle(&temp, &mut domain, &mut model, intent, &mut host);
    let saved = temp.store.load().expect("reload");
    for id in &ids {
        assert_eq!(saved.get(*id).expect("task").status, HumanStatus::Started);
    }
    handle(&temp, &mut domain, &mut model, BoardIntent::Undo, &mut host);
    let saved = temp.store.load().expect("reload");
    assert_eq!(
        saved.get(ids[0]).expect("task").status,
        HumanStatus::Blocked
    );
    assert!(saved.get(ids[0]).expect("task").block.is_some());
    assert_eq!(saved.get(ids[1]).expect("task").status, HumanStatus::Open);
}

/// `ctrl+s` on a blocked task whose agent still runs sends it the unblock, like `ctrl+b`.
#[test]
fn ctrl_s_on_a_blocked_task_sends_its_running_agent_the_unblock() {
    let temp = Temp::new("ctrl-s-blocked-agent", &["builder"]);
    let (mut domain, mut model, ids) = board(&temp, &["agent asks"]);
    dispatched_before(&temp, &mut domain, &mut model, ids[0], HumanStatus::Started);
    blocked_row(&temp, &mut domain, &mut model, ids[0]);
    domain
        .reply(ids[0], "use postgres", crate::domain::OWNER)
        .expect("reply");
    temp.store.reload_merge_save(&mut domain).expect("save");
    model.sync_from_domain(&domain);
    let mut host = fake_host(&temp);
    agent_running(&domain, &mut host, ids[0]);
    let intent = ctrl_s(&model);
    handle(&temp, &mut domain, &mut model, intent, &mut host);
    let saved = temp.store.load().expect("reload");
    assert_eq!(
        saved.get(ids[0]).expect("task").status,
        HumanStatus::Started
    );
    assert_eq!((host.launched, host.ran), (0, 0), "no relaunch");
    assert_eq!(
        host.prompts,
        [(
            "w0:p1".to_string(),
            "[tsk T1 unblocked] use postgres".to_string()
        )]
    );
}

/// A cursor task `ctrl+s` cannot start says why on the status row.
#[test]
fn ctrl_s_on_a_task_it_cannot_start_says_why() {
    let temp = Temp::new("ctrl-s-refusal", &["builder"]);
    let (mut domain, mut model, ids) = board(&temp, &["in review", "running", "finished"]);
    domain
        .review(
            ids[0],
            crate::domain::ReviewDraft::from_input(Some("did it"), &[], None, Default::default())
                .expect("draft"),
            "builder",
        )
        .expect("review");
    domain
        .set_status(ids[1], HumanStatus::Started)
        .expect("started");
    domain.set_status(ids[2], HumanStatus::Done).expect("done");
    temp.store.reload_merge_save(&mut domain).expect("save");
    model.sync_from_domain(&domain);
    let mut host = fake_host(&temp);
    for (id, expected) in [
        (ids[0], "T1 is in review: ctrl+r or the task page"),
        (ids[1], "T2 is already started"),
    ] {
        select(&mut domain, &mut model, id);
        let intent = ctrl_s(&model);
        handle(&temp, &mut domain, &mut model, intent, &mut host);
        assert_eq!(model.message(), Some(expected));
    }
    apply_intent(&mut domain, &mut model, BoardIntent::ToggleDoneDrawer, None).expect("drawer");
    select(&mut domain, &mut model, ids[2]);
    let intent = ctrl_s(&model);
    handle(&temp, &mut domain, &mut model, intent, &mut host);
    assert_eq!(
        model.message(),
        Some("T3 is done: ctrl+n or ctrl+o reopens it")
    );
    let saved = temp.store.load().expect("reload");
    assert_eq!(saved.get(ids[0]).expect("task").status, HumanStatus::Review);
    assert_eq!(saved.get(ids[2]).expect("task").status, HumanStatus::Done);
}

/// The brief's proof: a send-back carries two entries saved earlier with `Shift+Enter` and
/// the box's text, in order, skipping one you deleted, then the failed checks.
#[test]
fn a_send_back_delivers_two_saved_entries_and_the_box_skipping_a_deleted_one() {
    let temp = Temp::new("send-back-proof", &["builder"]);
    let (mut domain, mut model, ids) = board(&temp, &["review me"]);
    dispatched_before(&temp, &mut domain, &mut model, ids[0], HumanStatus::Started);
    review_page(&temp, &mut domain, &mut model, ids[0], &["no flicker"]);
    domain
        .set_check(ids[0], 0, crate::domain::CheckState::Failed)
        .expect("fail");
    temp.store.reload_merge_save(&mut domain).expect("save");
    saved_entries(&temp, &mut domain, &mut model, ids[0], &["first", "second"]);
    let mut host = fake_host(&temp);
    agent_running(&domain, &mut host, ids[0]);
    apply_intent(&mut domain, &mut model, BoardIntent::BeginReply, None).expect("r");
    apply_intent(
        &mut domain,
        &mut model,
        BoardIntent::EditInsertText("third".into()),
        None,
    )
    .expect("type");
    let send = page_key(
        &temp,
        &mut domain,
        &mut model,
        &mut host,
        KeyCode::Char('s'),
        KeyModifiers::CONTROL,
    );
    assert_eq!(send, BoardIntent::ReplySaveUnblock);
    assert_eq!(
        host.prompts,
        [(
            "w0:p1".to_string(),
            "[tsk T1 sent back] 1. first\n2. second\n3. third\nFailed checks: no flicker"
                .to_string()
        )]
    );
    assert_eq!(
        model.message(),
        Some("started · 3 feedback entries sent to @builder")
    );
}

/// Palette **set status: ready** or **started** on a blocked task, and **started** on a
/// review, send the closed record to the running agent, as the reply box's `ctrl+s` does.
#[test]
fn palette_status_changes_deliver_the_closed_record() {
    for (status, word) in [
        (HumanStatus::Ready, "ready"),
        (HumanStatus::Started, "started"),
    ] {
        let temp = Temp::new("palette-unblock", &["builder"]);
        let (mut domain, mut model, ids) = board(&temp, &["agent asks"]);
        dispatched_before(&temp, &mut domain, &mut model, ids[0], HumanStatus::Started);
        blocked_row(&temp, &mut domain, &mut model, ids[0]);
        saved_entries(
            &temp,
            &mut domain,
            &mut model,
            ids[0],
            &["use postgres", "add an index"],
        );
        select(&mut domain, &mut model, ids[0]);
        let mut host = fake_host(&temp);
        agent_running(&domain, &mut host, ids[0]);
        handle(
            &temp,
            &mut domain,
            &mut model,
            BoardIntent::SetStatus(status),
            &mut host,
        );
        assert_eq!(
            temp.store
                .load()
                .expect("load")
                .get(ids[0])
                .expect("task")
                .status,
            status
        );
        assert_eq!(
            host.prompts,
            [(
                "w0:p1".to_string(),
                "[tsk T1 unblocked] 1. use postgres\n2. add an index".to_string()
            )],
            "{word}"
        );
        assert_eq!(
            model.message().map(str::to_string),
            Some(format!("{word} · 2 replies sent to @builder"))
        );
    }

    let temp = Temp::new("palette-send-back", &["builder"]);
    let (mut domain, mut model, ids) = board(&temp, &["review me"]);
    dispatched_before(&temp, &mut domain, &mut model, ids[0], HumanStatus::Started);
    in_review_with_a_failed_check(&temp, &mut domain, &mut model, ids[0]);
    saved_entries(
        &temp,
        &mut domain,
        &mut model,
        ids[0],
        &["fix the peak", "and the dip"],
    );
    select(&mut domain, &mut model, ids[0]);
    let mut host = fake_host(&temp);
    agent_running(&domain, &mut host, ids[0]);
    handle(
        &temp,
        &mut domain,
        &mut model,
        BoardIntent::SetStatus(HumanStatus::Started),
        &mut host,
    );
    assert_eq!(
        host.prompts,
        [(
            "w0:p1".to_string(),
            "[tsk T1 sent back] 1. fix the peak\n2. and the dip\nFailed checks: no flicker"
                .to_string()
        )]
    );
    assert_eq!(
        model.message(),
        Some("started · 2 feedback entries sent to @builder")
    );
}

/// A marked start that opens the bulk card: its start-only rows (a review and a block,
/// each with a running agent) send their closed records once the start is saved, next to
/// the launch of the never-dispatched row. The status row counts what went out.
#[test]
fn a_marked_start_through_the_card_delivers_each_closed_record() {
    let temp = Temp::new("closing-bulk-card", &["builder"]);
    let (mut domain, mut model, ids) = board(&temp, &["in review", "blocked", "never launched"]);
    dispatched_in(
        &temp,
        &mut domain,
        &mut model,
        ids[0],
        HumanStatus::Started,
        "w5",
    );
    in_review_with_a_failed_check(&temp, &mut domain, &mut model, ids[0]);
    saved_entries(
        &temp,
        &mut domain,
        &mut model,
        ids[0],
        &["fix the peak", "and the dip"],
    );
    dispatched_in(
        &temp,
        &mut domain,
        &mut model,
        ids[1],
        HumanStatus::Started,
        "w6",
    );
    blocked_row(&temp, &mut domain, &mut model, ids[1]);
    saved_entries(&temp, &mut domain, &mut model, ids[1], &["use postgres"]);
    domain
        .assign(ids[2], Some("builder".into()))
        .expect("assign");
    temp.store.reload_merge_save(&mut domain).expect("save");
    model.sync_from_domain(&domain);
    let mut host = fake_host(&temp);
    agent_running_in(&domain, &mut host, ids[0], "w5");
    agent_running_in(&domain, &mut host, ids[1], "w6");
    apply_intent(&mut domain, &mut model, BoardIntent::ToggleMarkMode, None).expect("mark");
    for id in &ids {
        select(&mut domain, &mut model, *id);
        apply_intent(&mut domain, &mut model, BoardIntent::MarkToggle, None).expect("mark");
    }
    handle(
        &temp,
        &mut domain,
        &mut model,
        BoardIntent::SetStatus(HumanStatus::Started),
        &mut host,
    );
    let prompt = model.dispatch_prompt().expect("bulk card").clone();
    assert_eq!(prompt.launch.len(), 1);
    assert_eq!(prompt.start_only.len(), 2);
    assert!(
        host.prompts.is_empty(),
        "nothing before the card is confirmed"
    );
    handle(
        &temp,
        &mut domain,
        &mut model,
        BoardIntent::ConfirmDispatch,
        &mut host,
    );
    assert_eq!(host.ran, 1, "the never-dispatched row launches");
    let mut prompts = host.prompts.clone();
    prompts.sort();
    assert_eq!(
        prompts,
        [
            (
                "w5:p1".to_string(),
                "[tsk T1 sent back] 1. fix the peak\n2. and the dip\nFailed checks: no flicker"
                    .to_string()
            ),
            (
                "w6:p1".to_string(),
                "[tsk T2 unblocked] use postgres".to_string()
            ),
        ]
    );
    let message = model.message().expect("status row");
    assert!(
        message.ends_with(
            "started · sent back to 1 agent with 2 feedback entries · 1 reply sent to 1 agent"
        ),
        "{message}"
    );
}

/// The reply to one of two marked tasks is on its way still, as to a machine that is slow. The
/// line says how the first went, quit waits, and the last line counts both.
#[test]
fn a_marked_unblock_counts_a_reply_that_landed_before_the_others() {
    let temp = Temp::new("closing-one-by-one", &["builder"]);
    let (mut domain, mut model, ids) = board(&temp, &["one asks", "two asks"]);
    let mut host = fake_host(&temp);
    for (id, workspace) in ids.iter().zip(["w1", "w2"]) {
        let started = HumanStatus::Started;
        dispatched_in(&temp, &mut domain, &mut model, *id, started, workspace);
        blocked_row(&temp, &mut domain, &mut model, *id);
        domain
            .reply(*id, "use postgres", crate::domain::OWNER)
            .expect("reply");
        temp.store.reload_merge_save(&mut domain).expect("save");
        agent_running_in(&domain, &mut host, *id, workspace);
    }
    model.sync_from_domain(&domain);
    host.held_replies = Some(Vec::new());
    apply_intent(&mut domain, &mut model, BoardIntent::ToggleMarkMode, None).expect("mark");
    for id in &ids {
        select(&mut domain, &mut model, *id);
        apply_intent(&mut domain, &mut model, BoardIntent::MarkToggle, None).expect("mark");
    }
    let start = BoardIntent::SetStatus(HumanStatus::Ready);
    handle(&temp, &mut domain, &mut model, start, &mut host);
    let message = model.message().expect("status row").to_string();
    assert!(
        message.ends_with("ready · reply sent to @builder"),
        "{message}"
    );
    assert!(model.replies_running());
    handle(&temp, &mut domain, &mut model, BoardIntent::Quit, &mut host);
    assert_eq!(
        model.message(),
        Some("a reply is still being sent · quit when it finishes")
    );

    let held = host.held_replies.take().expect("held");
    let [(batch, job)] = held.as_slice() else {
        panic!("one waits: {held:?}");
    };
    batch.land(crate::dispatch::run_reply_job(job, &mut host));
    super::board_background_step(
        &temp.store,
        &mut domain,
        &mut model,
        &mut SaveRecovery::new(),
        HostKind::Herdr,
        &mut host,
        &mut |_| {},
    )
    .expect("background step");
    assert_eq!(model.message(), Some("ready · 2 replies sent to 2 agents"));
    assert!(!model.replies_running());
    assert_eq!(host.prompts.len(), 2);
}

/// A marked start where nothing launches but a row says why (a desk task): the plain batch
/// sends the review's closed round to its running agent, after the no-launch note.
#[test]
fn a_marked_no_launch_start_delivers_the_closed_record() {
    let temp = Temp::new("closing-no-launch-batch", &["builder"]);
    let (mut domain, mut model, ids) = board(&temp, &["in review"]);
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
    let mut model = BoardModel::from_domain(&domain, None);
    model.set_agent_profiles(&temp.profiles());
    let mut host = fake_host(&temp);
    agent_running_in(&domain, &mut host, ids[0], "w5");
    apply_intent(&mut domain, &mut model, BoardIntent::ToggleMarkMode, None).expect("mark");
    for id in [ids[0], desk] {
        select(&mut domain, &mut model, id);
        apply_intent(&mut domain, &mut model, BoardIntent::MarkToggle, None).expect("mark");
    }
    handle(
        &temp,
        &mut domain,
        &mut model,
        BoardIntent::SetStatus(HumanStatus::Started),
        &mut host,
    );
    assert_eq!(model.dispatch_prompt(), None, "no card: nothing launches");
    let saved = temp.store.load().expect("load");
    assert_eq!(saved.get(desk).expect("desk").status, HumanStatus::Started);
    assert_eq!(
        host.prompts,
        [(
            "w5:p1".to_string(),
            "[tsk T1 sent back] fix the peak Failed checks: no flicker".to_string()
        )]
    );
    let message = model.message().expect("status row");
    assert!(message.contains("no launch"), "{message}");
    assert!(
        message.ends_with(" · started · feedback sent to @builder"),
        "{message}"
    );
}

/// `n` on the relaunch card starts the task without relaunching. If the agent turns up
/// running by then (Herdr's detection lagged), it gets the block's replies.
#[test]
fn start_without_relaunch_delivers_to_an_agent_found_running() {
    let temp = Temp::new("closing-start-without-relaunch", &["builder"]);
    let (mut domain, mut model, ids) = board(&temp, &["agent asks"]);
    dispatched_before(&temp, &mut domain, &mut model, ids[0], HumanStatus::Started);
    blocked_row(&temp, &mut domain, &mut model, ids[0]);
    saved_entries(&temp, &mut domain, &mut model, ids[0], &["use postgres"]);
    select(&mut domain, &mut model, ids[0]);
    let mut host = fake_host(&temp);
    host.agent = Some(false);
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
    agent_running(&domain, &mut host, ids[0]);
    handle(
        &temp,
        &mut domain,
        &mut model,
        BoardIntent::StartWithoutRelaunch,
        &mut host,
    );
    assert_eq!(host.ran, 0, "nothing relaunched");
    assert_eq!(
        temp.store
            .load()
            .expect("load")
            .get(ids[0])
            .expect("task")
            .status,
        HumanStatus::Started
    );
    assert_eq!(
        host.prompts,
        [(
            "w0:p1".to_string(),
            "[tsk T1 unblocked] use postgres".to_string()
        )]
    );
    assert_eq!(model.message(), Some("started · reply sent to @builder"));
}

/// A single assigned task that cannot launch here (a desk task) starts plainly and says
/// why. It was never dispatched, so it has no agent to send its replies to.
#[test]
fn a_single_no_launch_start_sends_nothing() {
    let temp = Temp::new("closing-single-no-launch", &["builder"]);
    let mut domain = DomainState::new();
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
    let mut model = BoardModel::from_domain(&domain, None);
    model.set_agent_profiles(&temp.profiles());
    blocked_row(&temp, &mut domain, &mut model, desk);
    saved_entries(&temp, &mut domain, &mut model, desk, &["use postgres"]);
    select(&mut domain, &mut model, desk);
    let mut host = fake_host(&temp);
    host.agent = Some(true);
    handle(
        &temp,
        &mut domain,
        &mut model,
        BoardIntent::SetStatus(HumanStatus::Started),
        &mut host,
    );
    assert_eq!(
        temp.store
            .load()
            .expect("load")
            .get(desk)
            .expect("task")
            .status,
        HumanStatus::Started
    );
    assert!(host.prompts.is_empty());
    assert_eq!(
        model.message().map(str::to_string),
        Some(dispatch::no_launch_message(dispatch::NO_LAUNCH_DESK))
    );
}

/// Several deliveries at once count their entries and keep send-backs apart from unblocks.
#[test]
fn the_closing_summary_counts_entries_by_kind() {
    let message = |label: &'static str, entries: usize| dispatch::ClosingMessage {
        label,
        noun: String::new(),
        text: None,
        entries,
    };
    let mut summary = crate::app::ClosingSummary::default();
    summary.add(
        "started",
        &message("sent back", 2),
        &dispatch::Delivery::Sent,
    );
    summary.add(
        "started",
        &message("sent back", 1),
        &dispatch::Delivery::Sent,
    );
    summary.add(
        "started",
        &message("unblocked", 2),
        &dispatch::Delivery::Sent,
    );
    summary.add(
        "started",
        &message("unblocked", 1),
        &dispatch::Delivery::NotInPane,
    );
    assert_eq!(
        summary.line(),
        "started · sent back to 2 agents with 3 feedback entries · 2 replies sent to 1 agent \
         · 1 not sent, kept on its task"
    );
    let mut summary = crate::app::ClosingSummary::default();
    summary.add("ready", &message("unblocked", 0), &dispatch::Delivery::Sent);
    summary.add(
        "ready",
        &message("unblocked", 1),
        &dispatch::Delivery::AgentWaiting,
    );
    summary.add(
        "ready",
        &message("unblocked", 1),
        &dispatch::Delivery::NoHost,
    );
    assert_eq!(
        summary.line(),
        "ready · unblocked 1 agent · 2 not sent, kept on their tasks"
    );
}

/// `r` on a blocked board row opens the reply box under the row, with why and needs
/// above it; `ctrl+s` stores the reply, starts the task and sends it to the running agent,
/// then hands the keys back to the board.
#[test]
fn r_on_a_blocked_row_replies_inline_and_delivers() {
    for width in [80, 140] {
        let temp = Temp::new("row-reply", &["builder"]);
        let (mut domain, mut model, ids) = board(&temp, &["agent asks", "other work"]);
        dispatched_before(&temp, &mut domain, &mut model, ids[0], HumanStatus::Started);
        blocked_row(&temp, &mut domain, &mut model, ids[0]);
        assert_eq!(model.input_mode(), BoardInputMode::Normal);
        let intent = key(&model, KeyCode::Char('r'), KeyModifiers::NONE);
        assert_eq!(intent, BoardIntent::BeginReply);
        apply_intent(&mut domain, &mut model, intent, None).expect("open");
        assert_eq!(model.input_mode(), BoardInputMode::EditReply);
        assert_eq!(model.row_reply_task(), Some(ids[0]));
        apply_intent(
            &mut domain,
            &mut model,
            BoardIntent::EditInsertText("postgres".into()),
            None,
        )
        .expect("type");
        let (screen, cursor) = board_screen(&model, width, 30);
        let row = screen
            .lines()
            .position(|line| line.contains("agent asks"))
            .expect("row painted");
        let lines: Vec<&str> = screen.lines().collect();
        // The live line stays with its row and the reply box opens under it; an open
        // peek replaces the live line and paints below the box.
        let live = usize::from(lines[row + 1].contains("└─ @builder: a decision · "));
        assert_eq!(live == 1, !screen.contains("│ which db?"), "{screen}");
        let row = row + live;
        assert!(lines[row + 1].contains("why    which db?"), "{screen}");
        assert!(lines[row + 2].contains("needs  a decision"), "{screen}");
        assert!(lines[row + 3].contains("└ you  postgres"), "{screen}");
        let (_, y) = cursor.expect("caret placed");
        assert_eq!(usize::from(y), row + 3, "the caret sits in the draft");

        let mut host = fake_host(&temp);
        agent_running(&domain, &mut host, ids[0]);
        let save = key(&model, KeyCode::Char('s'), KeyModifiers::CONTROL);
        assert_eq!(save, BoardIntent::ReplySaveUnblock);
        handle(&temp, &mut domain, &mut model, save, &mut host);
        assert_eq!(host.prompts.len(), 1);
        assert!(host.prompts[0].1.ends_with("unblocked] postgres"));
        assert_eq!(model.message(), Some("started · reply sent to @builder"));
        assert_eq!(model.input_mode(), BoardInputMode::Normal);
        assert_eq!(model.row_reply_task(), None, "the box closed on landing");
        let saved = temp.store.load().expect("reload");
        assert_eq!(
            saved.get(ids[0]).expect("task").status,
            HumanStatus::Started
        );
        assert_eq!(last_reply(&saved, ids[0]).as_deref(), Some("postgres"));
    }
}

/// A long multi-line draft scrolls the list so the caret stays on screen, even after
/// moving back to its first line.
#[test]
fn the_row_reply_caret_stays_visible_in_a_long_draft() {
    let temp = Temp::new("row-reply-caret", &["builder"]);
    let (mut domain, mut model, ids) = board(&temp, &["agent asks"]);
    blocked_row(&temp, &mut domain, &mut model, ids[0]);
    apply_intent(&mut domain, &mut model, BoardIntent::BeginReply, None).expect("r");
    let draft = (1..=40)
        .map(|line| format!("line {line:02}"))
        .collect::<Vec<_>>()
        .join("\n");
    apply_intent(
        &mut domain,
        &mut model,
        BoardIntent::EditInsertText(draft),
        None,
    )
    .expect("type");
    let caret_line = |model: &BoardModel| {
        let (screen, cursor) = board_screen(model, 80, 18);
        let (_, y) = cursor.expect("caret placed");
        screen
            .lines()
            .nth(usize::from(y))
            .expect("caret row on screen")
            .to_string()
    };
    assert!(caret_line(&model).contains("line 40"), "the end is in view");
    for _ in 0..45 {
        apply_intent(&mut domain, &mut model, BoardIntent::EditMoveUp, None).expect("up");
    }
    assert!(
        caret_line(&model).contains("line 01"),
        "the first line scrolled into view"
    );
}

/// A refresh that takes the row off the list (finished elsewhere) keeps the draft on
/// screen with the changed-block refusal, and the box still owns input.
#[test]
fn the_row_reply_box_survives_its_row_leaving_the_list() {
    let temp = Temp::new("row-reply-orphan", &["builder"]);
    let (mut domain, mut model, ids) = board(&temp, &["finished elsewhere"]);
    blocked_row(&temp, &mut domain, &mut model, ids[0]);
    apply_intent(&mut domain, &mut model, BoardIntent::BeginReply, None).expect("r");
    apply_intent(
        &mut domain,
        &mut model,
        BoardIntent::EditInsertText("my draft".into()),
        None,
    )
    .expect("type");
    elsewhere(&temp, |other| other.complete(ids[0]).expect("done"));
    let disk = temp.store.load().expect("load");
    domain.merge_tasks_from_disk(&disk);
    model.sync_from_domain(&domain);
    assert_eq!(model.input_mode(), BoardInputMode::EditReply);
    assert_eq!(model.reply_draft(), Some("my draft"));
    let (screen, cursor) = board_screen(&model, 80, 24);
    assert!(screen.contains("not on this list"), "{screen}");
    assert!(screen.contains("└ you  my draft"), "{screen}");
    assert!(
        screen.contains("this block was closed or replaced elsewhere"),
        "{screen}"
    );
    let (_, y) = cursor.expect("caret placed");
    assert!(screen
        .lines()
        .nth(usize::from(y))
        .is_some_and(|line| line.contains("my draft")));
    // Typing keeps the refusal; Esc closes the box back to the board.
    apply_intent(
        &mut domain,
        &mut model,
        BoardIntent::EditInsertText("!".into()),
        None,
    )
    .expect("type");
    assert!(board_screen(&model, 80, 24)
        .0
        .contains("this block was closed or replaced elsewhere"));
    apply_intent(&mut domain, &mut model, BoardIntent::CancelEdit, None).expect("esc");
    assert_eq!(model.input_mode(), BoardInputMode::Normal);
}

/// Shift+Enter on the row's box stores the reply only; Esc discards a draft. Both return
/// the keys to the board.
#[test]
fn the_row_reply_box_saves_without_sending_and_cancels() {
    let temp = Temp::new("row-reply-save", &["builder"]);
    let (mut domain, mut model, ids) = board(&temp, &["agent asks"]);
    dispatched_before(&temp, &mut domain, &mut model, ids[0], HumanStatus::Started);
    blocked_row(&temp, &mut domain, &mut model, ids[0]);
    apply_intent(&mut domain, &mut model, BoardIntent::BeginReply, None).expect("open");
    apply_intent(
        &mut domain,
        &mut model,
        BoardIntent::EditInsertText("later".into()),
        None,
    )
    .expect("type");
    apply_intent(&mut domain, &mut model, BoardIntent::CancelEdit, None).expect("esc");
    assert_eq!(model.input_mode(), BoardInputMode::Normal);
    assert_eq!(model.row_reply_task(), None);

    apply_intent(&mut domain, &mut model, BoardIntent::BeginReply, None).expect("open");
    apply_intent(
        &mut domain,
        &mut model,
        BoardIntent::EditInsertText("postgres".into()),
        None,
    )
    .expect("type");
    let mut host = fake_host(&temp);
    host.agent = Some(true);
    let save = key(&model, KeyCode::Enter, KeyModifiers::SHIFT);
    assert_eq!(save, BoardIntent::ReplySave);
    handle(&temp, &mut domain, &mut model, save, &mut host);
    assert!(host.prompts.is_empty());
    assert_eq!(model.input_mode(), BoardInputMode::Normal);
    let saved = temp.store.load().expect("reload");
    let task = saved.get(ids[0]).expect("task");
    assert_eq!(task.status, HumanStatus::Blocked);
    assert_eq!(last_reply(&saved, ids[0]).as_deref(), Some("postgres"));
}

/// The row's box outlives a failed save: Cancel keeps the draft open, Retry lands it.
#[cfg(unix)]
#[test]
fn the_row_reply_box_outlives_a_failed_save() {
    use std::os::unix::fs::PermissionsExt;
    for retry in [true, false] {
        let temp = Temp::new("row-reply-recovery", &["builder"]);
        let (mut domain, mut model, ids) = board(&temp, &["agent asks"]);
        blocked_row(&temp, &mut domain, &mut model, ids[0]);
        apply_intent(&mut domain, &mut model, BoardIntent::BeginReply, None).expect("r");
        apply_intent(
            &mut domain,
            &mut model,
            BoardIntent::EditInsertText("postgres".into()),
            None,
        )
        .expect("type");
        let mut host = fake_host(&temp);
        let mut recovery = SaveRecovery::new();
        let mut step = |domain: &mut DomainState,
                        model: &mut BoardModel,
                        recovery: &mut SaveRecovery<DomainState>,
                        intent: BoardIntent| {
            handle_board_intent_with_host(
                &temp.store,
                domain,
                model,
                intent,
                recovery,
                false,
                HostKind::Herdr,
                &mut host,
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
            BoardIntent::ReplySave,
        );
        std::fs::set_permissions(&temp.dir, std::fs::Permissions::from_mode(0o700))
            .expect("unlock");
        assert!(recovery.is_pending());
        assert_eq!(model.reply_draft(), Some("postgres"), "the box is held");
        let answer = if retry {
            BoardIntent::RetrySave
        } else {
            BoardIntent::CancelSave
        };
        step(&mut domain, &mut model, &mut recovery, answer);
        assert!(!recovery.is_pending());
        if retry {
            assert_eq!(model.row_reply_task(), None, "the reply landed");
            assert_eq!(model.input_mode(), BoardInputMode::Normal);
        } else {
            assert_eq!(model.reply_draft(), Some("postgres"), "the draft stays");
            assert_eq!(model.input_mode(), BoardInputMode::EditReply);
        }
    }
}

/// `r` on a row that is not blocked says so; with marks it answers the cursor row only.
#[test]
fn r_answers_the_cursor_row_only_and_refuses_unblocked_rows() {
    let temp = Temp::new("row-reply-refuse", &["builder"]);
    let (mut domain, mut model, ids) = board(&temp, &["blocked one", "plain one"]);
    blocked_row(&temp, &mut domain, &mut model, ids[0]);
    select(&mut domain, &mut model, ids[1]);
    apply_intent(&mut domain, &mut model, BoardIntent::BeginReply, None).expect("r");
    assert_eq!(model.message(), Some("not blocked or in review"));
    assert_eq!(model.input_mode(), BoardInputMode::Normal);

    apply_intent(&mut domain, &mut model, BoardIntent::ToggleMarkMode, None).expect("M");
    apply_intent(&mut domain, &mut model, BoardIntent::MarkToggle, None).expect("mark");
    assert!(!model.marked_ids().is_empty());
    select(&mut domain, &mut model, ids[0]);
    apply_intent(&mut domain, &mut model, BoardIntent::BeginReply, None).expect("r");
    assert_eq!(model.row_reply_task(), Some(ids[0]));
    assert!(
        !model.marked_ids().is_empty(),
        "marks stay; the box ignores them"
    );
}
