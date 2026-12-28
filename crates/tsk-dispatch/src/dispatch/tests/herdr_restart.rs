use crate::domain::{AgentHost, Dispatch, DomainState, Task};

use super::super::naming::{anchor_named_pane, rename_when_detected, Rename};
use super::super::reply::path_within;
use super::super::system::herdr::{
    herdr_agent_pane, herdr_agent_pane_labelled, pane_anchor_of, rename_outcome,
};
use super::super::*;

/// A Herdr server restart clears every agent's name but keeps pane labels: delivery finds the
/// agent's pane by its label and names an unnamed agent in that pane, inside the worktree,
/// again before it sends.
#[cfg(test)]
mod herdr_restart_tests {
    use std::collections::VecDeque;
    use std::fs;
    use std::path::{Path, PathBuf};
    use std::sync::atomic::{AtomicU64, Ordering};
    use std::time::{Duration, SystemTime};

    use serde_json::json;

    use super::*;
    use crate::domain::{ProvenanceOrigin, TaskScope};

    static NEXT: AtomicU64 = AtomicU64::new(0);

    /// A scratch worktree, removed on drop.
    struct Scratch(PathBuf);

    impl Scratch {
        fn new() -> Self {
            let dir = std::env::temp_dir().join(format!(
                "tsk-herdr-restart-{}-{}",
                std::process::id(),
                NEXT.fetch_add(1, Ordering::SeqCst)
            ));
            fs::create_dir_all(dir.join("worktree/src")).expect("worktree");
            fs::create_dir_all(dir.join("worktree-other")).expect("sibling");
            fs::create_dir_all(dir.join("elsewhere")).expect("elsewhere");
            Self(dir)
        }
        fn worktree(&self) -> PathBuf {
            self.0.join("worktree")
        }
    }

    impl Drop for Scratch {
        fn drop(&mut self) {
            let _ = fs::remove_dir_all(&self.0);
        }
    }

    /// The pane `w2:p1`: its agent's live name, its label and cwd, and what a rename does.
    #[derive(Default)]
    struct Pane {
        /// `None`: no agent in the pane.
        agent: Option<Option<String>>,
        /// Names the agent reads after each rename lands, oldest first; else the rename's name.
        after_rename: VecDeque<Option<String>>,
        anchor: PaneAnchor,
        rename_error: Option<RenameError>,
        renames: Vec<String>,
        labels: Vec<String>,
        prompts: Vec<String>,
        /// `pane get` reads of the pane's label and cwd.
        anchor_reads: usize,
    }

    impl DispatchHost for Pane {
        fn is_git_repo(&mut self, _: &Path) -> Result<bool, String> {
            Ok(true)
        }
        fn create_worktree(
            &mut self,
            _: &Path,
            _: &str,
            _: Option<&str>,
            _: &str,
        ) -> Result<CreatedWorktree, String> {
            Err("unused".into())
        }
        fn root_pane(&mut self, _: &str) -> Result<String, RootPaneError> {
            Ok("w2:p1".into())
        }
        fn run_in_pane(&mut self, _: &str, _: &str) -> Result<(), String> {
            Err("unused".into())
        }
        fn pane_agent(&mut self, _: &str) -> Result<PaneAgent, String> {
            Ok(match &self.agent {
                Some(name) => PaneAgent::Present { name: name.clone() },
                None => PaneAgent::Absent,
            })
        }
        fn pane_anchor(&mut self, _: &str) -> Result<PaneAnchor, String> {
            self.anchor_reads += 1;
            Ok(self.anchor.clone())
        }
        fn rename_agent(&mut self, _: &str, name: &str) -> Result<(), RenameError> {
            self.renames.push(name.into());
            if let Some(error) = self.rename_error.clone() {
                return Err(error);
            }
            let next = self
                .after_rename
                .pop_front()
                .unwrap_or_else(|| Some(name.into()));
            self.agent = Some(next);
            Ok(())
        }
        fn label_pane(&mut self, _: &str, label: &str) -> Result<(), String> {
            self.labels.push(label.into());
            self.anchor.label = Some(label.into());
            Ok(())
        }
        fn prompt_agent(&mut self, _: &str, text: &str) -> Result<(), PromptError> {
            self.prompts.push(text.into());
            Ok(())
        }
    }

    fn dispatched(worktree: &Path, host: AgentHost) -> Task {
        let mut state = DomainState::new();
        let id = state
            .create_assigned(
                "Restarted",
                None,
                TaskScope::Project {
                    path: "/repos/app".into(),
                },
                ProvenanceOrigin::Manual,
                None,
                Some("claude".into()),
            )
            .expect("task");
        state.assign_numbers_for_persistence();
        let mut task = state.get(id).expect("task").clone();
        task.dispatch = Some(Dispatch {
            argv: vec!["claude".into()],
            worktree: worktree.to_string_lossy().into_owned(),
            branch: "tsk/t1-restarted".into(),
            base: None,
            base_ref: None,
            base_commit: None,
            base_remote: None,
            host,
            session: "w2".into(),
            at: SystemTime::now(),
            cleaned: false,
            env: None,
            operation_id: None,
        });
        task
    }

    fn expected(task: &Task) -> String {
        agent_name(task.number.expect("number"), "claude")
    }

    /// The pane after a restart: an unnamed agent, the label tsk set, a cwd in the worktree.
    fn restored(task: &Task, cwd: &Path) -> Pane {
        Pane {
            agent: Some(None),
            anchor: PaneAnchor {
                label: Some(expected(task)),
                cwd: Some(cwd.to_string_lossy().into_owned()),
            },
            ..Pane::default()
        }
    }

    fn unnamed() -> AgentCheck {
        AgentCheck::Running {
            pane: "w2:p1".into(),
            name: None,
            label: None,
        }
    }

    /// The route's pane list shows the pane's label: the send reads no label again, so a
    /// Herdr reply costs the pane list, two agent reads and the prompt. A pane the route saw
    /// unlabelled is read fresh before it is labelled, as before.
    #[test]
    fn a_reply_to_a_pane_the_route_saw_labelled_reads_its_label_no_more() {
        let scratch = Scratch::new();
        let task = dispatched(&scratch.worktree(), AgentHost::Herdr);
        let running = |label: Option<String>| AgentCheck::Running {
            pane: "w2:p1".into(),
            name: Some(expected(&task)),
            label,
        };
        for seen in [Some(expected(&task)), Some("my label".to_string())] {
            let mut host = Pane {
                agent: Some(Some(expected(&task))),
                ..Pane::default()
            };
            let delivery = deliver_reply(&task, &running(seen), "unblocked", None, &mut host);
            assert_eq!(delivery, Some(Delivery::Sent));
            assert_eq!(host.prompts.len(), 1);
            assert_eq!(host.anchor_reads, 0, "no label read");
            assert!(host.labels.is_empty(), "a labelled pane keeps its label");
        }
        let mut host = Pane {
            agent: Some(Some(expected(&task))),
            ..Pane::default()
        };
        let delivery = deliver_reply(&task, &running(None), "unblocked", None, &mut host);
        assert_eq!(delivery, Some(Delivery::Sent));
        assert_eq!(host.anchor_reads, 1, "read fresh before labelling");
        assert_eq!(host.labels, [expected(&task)]);
    }

    #[test]
    fn a_herdr_pane_list_gives_the_agent_pane_with_its_label() {
        let list = serde_json::json!({"result": {"panes": [
            {"pane_id": "w1:p1", "label": ""},
            {"pane_id": "w1:p2", "label": "t1-claude"},
        ]}});
        assert_eq!(
            herdr_agent_pane_labelled(&list, Some("t1-claude")),
            Some(("w1:p2".into(), Some("t1-claude".into())))
        );
        // No pane carries the name: the root pane, whose empty label is none.
        assert_eq!(
            herdr_agent_pane_labelled(&list, Some("t2-claude")),
            Some(("w1:p1".into(), None))
        );
        assert_eq!(herdr_agent_pane(&list, None), Some("w1:p1".into()));
        assert_eq!(
            herdr_agent_pane_labelled(&serde_json::json!({"result": {"panes": []}}), None),
            None
        );
    }

    #[test]
    fn herdr_agent_pane_labelled_never_falls_back_to_review_pane() {
        let only_reviewer = serde_json::json!({"result": {"panes": [
            {"pane_id": "w1:p2", "label": "review-t12-pi"},
        ]}});
        assert_eq!(
            herdr_agent_pane_labelled(&only_reviewer, Some("t12-claude")),
            None
        );
        assert_eq!(herdr_agent_pane_labelled(&only_reviewer, None), None);

        let reviewer_first_then_unlabelled = serde_json::json!({"result": {"panes": [
            {"pane_id": "w1:p2", "label": "review-t12-pi"},
            {"pane_id": "w1:p1", "label": ""},
        ]}});
        assert_eq!(
            herdr_agent_pane_labelled(&reviewer_first_then_unlabelled, Some("t12-claude")),
            Some(("w1:p1".into(), None))
        );
    }

    #[test]
    fn herdr_review_pane_helpers_read_protocol_22_shapes() {
        use super::super::super::system::herdr::{
            herdr_process_info_is_shell, herdr_review_pane_entry, herdr_split_pane_id,
        };
        let list = serde_json::json!({"result": {"panes": [
            {"pane_id": "w1:p1", "label": "t12-claude", "agent": "claude", "cwd": "/w"},
            {"pane_id": "w1:p2", "label": "review-t12-pi", "cwd": "/w", "foreground_cwd": "/w/sub"},
            {"pane_id": "w1:p3", "label": "review-t12-codex", "agent": "codex", "cwd": ""},
        ]}});
        assert_eq!(
            herdr_review_pane_entry(&list, "review-t12-pi"),
            Some(("w1:p2".into(), false, Some(PathBuf::from("/w/sub"))))
        );
        assert_eq!(
            herdr_review_pane_entry(&list, "review-t12-codex"),
            Some(("w1:p3".into(), true, None))
        );
        assert_eq!(herdr_review_pane_entry(&list, "review-t12-missing"), None);

        assert!(herdr_process_info_is_shell(&serde_json::json!({
            "result": {"type": "pane_process_info", "process_info": {
                "pane_id": "w1:p2", "shell_pid": 123, "foreground_process_group_id": 123,
                "foreground_processes": [{"pid": 123, "name": "zsh", "argv": ["-zsh"]}]
            }}
        })));
        // `exec vim` keeps shell_pid == fg_pgid, but foreground_processes names vim.
        assert!(!herdr_process_info_is_shell(&serde_json::json!({
            "result": {"type": "pane_process_info", "process_info": {
                "pane_id": "w1:p2", "shell_pid": 123, "foreground_process_group_id": 123,
                "foreground_processes": [{"pid": 123, "name": "vim", "argv": ["vim"]}]
            }}
        })));
        // Missing or empty foreground_processes stays conservatively busy.
        assert!(!herdr_process_info_is_shell(&serde_json::json!({
            "result": {"type": "pane_process_info", "process_info": {
                "pane_id": "w1:p2", "shell_pid": 123, "foreground_process_group_id": 123
            }}
        })));
        assert!(!herdr_process_info_is_shell(&serde_json::json!({
            "result": {"type": "pane_process_info", "process_info": {
                "pane_id": "w1:p2", "shell_pid": 123, "foreground_process_group_id": 123,
                "foreground_processes": []
            }}
        })));
        assert!(!herdr_process_info_is_shell(&serde_json::json!({
            "result": {"type": "pane_process_info", "process_info": {
                "pane_id": "w1:p2", "shell_pid": 123, "foreground_process_group_id": 456,
                "foreground_processes": [{"pid": 456, "name": "zsh", "argv": ["-zsh"]}]
            }}
        })));
        assert!(!herdr_process_info_is_shell(&serde_json::json!({
            "result": {"type": "pane_process_info", "process_info": {
                "pane_id": "w1:p2", "shell_pid": null, "foreground_process_group_id": null
            }}
        })));
        assert!(!herdr_process_info_is_shell(&serde_json::json!({})));

        assert_eq!(
            herdr_split_pane_id(&serde_json::json!({
                "result": {"type": "pane_info", "pane": {"pane_id": "w1:p9"}}
            })),
            Some("w1:p9".into())
        );
        assert_eq!(herdr_split_pane_id(&serde_json::json!({})), None);
    }

    #[test]
    fn herdr_review_pane_state_never_reuses_a_windows_pane_on_a_guess() {
        use super::super::super::review::ReviewPaneState;
        use super::super::super::system::herdr::herdr_review_pane_state;

        let cwd = Some(PathBuf::from("/w"));
        // Unix: agent -> Busy; confirmed shell -> Shell { cwd }; unconfirmed -> Busy.
        assert_eq!(
            herdr_review_pane_state(true, false, cwd.clone(), false),
            ReviewPaneState::Busy
        );
        assert_eq!(
            herdr_review_pane_state(true, true, cwd.clone(), false),
            ReviewPaneState::Busy
        );
        assert_eq!(
            herdr_review_pane_state(false, true, cwd.clone(), false),
            ReviewPaneState::Shell { cwd: cwd.clone() }
        );
        assert_eq!(
            herdr_review_pane_state(false, false, cwd.clone(), false),
            ReviewPaneState::Busy
        );

        // Windows: agent -> Busy; no agent -> Unconfirmed regardless of process-info result.
        assert_eq!(
            herdr_review_pane_state(true, false, cwd.clone(), true),
            ReviewPaneState::Busy
        );
        assert_eq!(
            herdr_review_pane_state(false, true, cwd.clone(), true),
            ReviewPaneState::Unconfirmed
        );
        assert_eq!(
            herdr_review_pane_state(false, false, None, true),
            ReviewPaneState::Unconfirmed
        );
    }

    #[test]
    fn herdr_missing_builder_pane_distinguishes_empty_and_reviewer_only_workspaces() {
        use super::super::super::system::herdr::herdr_missing_builder_pane;

        let empty = serde_json::json!({"result": {"panes": []}});
        assert_eq!(
            herdr_missing_builder_pane(&empty, "w1"),
            RootPaneError::Failed("herdr workspace w1 has no root pane".into())
        );

        let only_reviewer = serde_json::json!({"result": {"panes": [
            {"pane_id": "w1:p2", "label": "review-t12-pi"},
            {"pane_id": "w1:p3", "label": "review-t12"},
        ]}});
        assert_eq!(
            herdr_missing_builder_pane(&only_reviewer, "w1"),
            RootPaneError::Failed(
                "herdr workspace w1 has only a reviewer or diff pane left; close it to relaunch"
                    .into()
            )
        );
    }

    #[test]
    fn an_unnamed_agent_in_its_labelled_pane_inside_the_worktree_is_named_again_then_sent() {
        let scratch = Scratch::new();
        let task = dispatched(&scratch.worktree(), AgentHost::Herdr);
        // A subdirectory of the worktree counts, as does the worktree spelled another way.
        for cwd in [
            scratch.worktree(),
            scratch.worktree().join("src"),
            scratch.0.join("elsewhere/../worktree"),
        ] {
            let mut host = restored(&task, &cwd);
            let delivery = deliver_reply(&task, &unnamed(), "unblocked", Some("yes"), &mut host);
            assert_eq!(delivery, Some(Delivery::Sent), "{cwd:?}");
            assert_eq!(host.renames, [expected(&task)]);
            assert_eq!(host.prompts.len(), 1);
            assert!(
                host.prompts[0].ends_with("unblocked] yes"),
                "{:?}",
                host.prompts
            );
            assert!(host.labels.is_empty(), "the label was already there");
        }
    }

    #[test]
    fn an_unnamed_agent_outside_its_labelled_pane_or_worktree_never_receives_anything() {
        let scratch = Scratch::new();
        let task = dispatched(&scratch.worktree(), AgentHost::Herdr);
        let worktree = scratch.worktree();
        let reassigned = agent_name(task.number.expect("n"), "pi");
        type Tweak = Box<dyn Fn(&mut Pane)>;
        let cases: Vec<(&str, Tweak, usize, Delivery)> = vec![
            (
                "no label",
                Box::new(|pane| pane.anchor.label = None),
                0,
                Delivery::NotInPane,
            ),
            (
                "label of the task's earlier assignee",
                Box::new(move |pane| pane.anchor.label = Some(reassigned.clone())),
                0,
                Delivery::NotInPane,
            ),
            (
                "cwd outside the worktree",
                Box::new({
                    let elsewhere = scratch.0.join("elsewhere");
                    move |pane| pane.anchor.cwd = Some(elsewhere.to_string_lossy().into())
                }),
                0,
                Delivery::NotInPane,
            ),
            (
                "cwd a sibling sharing the worktree's prefix",
                Box::new({
                    let sibling = format!("{}-other", worktree.to_string_lossy());
                    move |pane| pane.anchor.cwd = Some(sibling.clone())
                }),
                0,
                Delivery::NotInPane,
            ),
            (
                "no cwd",
                Box::new(|pane| pane.anchor.cwd = None),
                0,
                Delivery::NotInPane,
            ),
            (
                "name taken by another agent",
                Box::new(|pane| {
                    pane.rename_error = Some(RenameError::Refused("agent_name_taken".into()))
                }),
                1,
                Delivery::NotInPane,
            ),
            (
                "Herdr fails the rename",
                Box::new(|pane| pane.rename_error = Some(RenameError::Failed("boom".into()))),
                1,
                Delivery::Unreachable("boom".into()),
            ),
            (
                "another name lands before the send",
                Box::new(|pane| pane.after_rename = [Some("t99-other".into())].into()),
                1,
                Delivery::NotInPane,
            ),
        ];
        for (case, tweak, renames, refusal) in cases {
            let mut host = restored(&task, &worktree);
            tweak(&mut host);
            let delivery = deliver_reply(&task, &unnamed(), "unblocked", Some("yes"), &mut host);
            assert_eq!(delivery, Some(refusal), "{case}");
            assert_eq!(host.renames.len(), renames, "{case}");
            assert!(host.prompts.is_empty(), "{case}: nothing is sent");
            assert!(host.labels.is_empty(), "{case}: no label is written");
        }
    }

    #[test]
    fn a_differently_named_agent_or_a_rex_dispatch_is_never_renamed() {
        let scratch = Scratch::new();
        let worktree = scratch.worktree();

        // Another agent's live name, in the check or on the read right before the send.
        let task = dispatched(&worktree, AgentHost::Herdr);
        let other = AgentCheck::Running {
            pane: "w2:p1".into(),
            name: Some("t99-other".into()),
            label: None,
        };
        let mut host = restored(&task, &worktree);
        assert_eq!(
            deliver_reply(&task, &other, "unblocked", None, &mut host),
            Some(Delivery::NotInPane)
        );
        let mut host = restored(&task, &worktree);
        host.agent = Some(Some("t99-other".into()));
        assert_eq!(
            deliver_reply(&task, &unnamed(), "unblocked", None, &mut host),
            Some(Delivery::NotInPane)
        );
        assert!(host.renames.is_empty() && host.prompts.is_empty());

        // Rex is untouched: an unnamed block is never its agent.
        let task = dispatched(&worktree, AgentHost::Rex);
        for check_name in [None, Some(expected(&task))] {
            let check = AgentCheck::Running {
                pane: "w2:p1".into(),
                name: check_name,
                label: None,
            };
            let mut host = restored(&task, &worktree);
            assert_eq!(
                deliver_reply(&task, &check, "unblocked", None, &mut host),
                Some(Delivery::NotInPane)
            );
            assert!(host.renames.is_empty() && host.prompts.is_empty());
        }
    }

    #[test]
    fn a_send_to_a_named_herdr_agent_labels_an_unlabelled_pane_and_keeps_any_other_label() {
        let scratch = Scratch::new();
        let worktree = scratch.worktree();
        let task = dispatched(&worktree, AgentHost::Herdr);
        let named = AgentCheck::Running {
            pane: "w2:p1".into(),
            name: Some(expected(&task)),
            label: None,
        };
        for (label, written) in [
            (None, vec![expected(&task)]),
            (Some(expected(&task)), vec![]),
            (Some("my notes".to_string()), vec![]),
        ] {
            let mut host = restored(&task, &worktree);
            host.agent = Some(Some(expected(&task)));
            host.anchor.label = label.clone();
            assert_eq!(
                deliver_reply(&task, &named, "reply", Some("yes"), &mut host),
                Some(Delivery::Sent)
            );
            assert_eq!(host.labels, written, "{label:?}");
            assert!(host.renames.is_empty());
        }

        // Nothing is labelled when nothing was sent.
        let mut host = restored(&task, &worktree);
        host.agent = Some(Some(expected(&task)));
        host.anchor.label = None;
        host.agent = Some(Some("t99-other".into()));
        assert_eq!(
            deliver_reply(&task, &named, "reply", Some("yes"), &mut host),
            Some(Delivery::NotInPane)
        );
        assert!(host.labels.is_empty());
    }

    #[test]
    fn a_deleted_worktree_a_stale_cwd_still_names_is_never_inside() {
        let scratch = Scratch::new();
        let gone = scratch.0.join("gone");
        assert!(!path_within(&gone, &gone));
        assert!(!path_within(&gone.join("src"), &gone));
        assert!(path_within(&scratch.worktree(), &scratch.worktree()));

        // The delivery refuses before any rename.
        let task = dispatched(&gone, AgentHost::Herdr);
        let mut host = restored(&task, &gone);
        assert_eq!(
            deliver_reply(&task, &unnamed(), "unblocked", Some("yes"), &mut host),
            Some(Delivery::NotInPane)
        );
        assert!(host.renames.is_empty() && host.prompts.is_empty());
    }

    /// A host that answers `herdr pane list` for `w2` and finds the agent's pane by label, as
    /// the system host does.
    struct Listed(serde_json::Value);

    impl DispatchHost for Listed {
        fn is_git_repo(&mut self, _: &Path) -> Result<bool, String> {
            Ok(true)
        }
        fn create_worktree(
            &mut self,
            _: &Path,
            _: &str,
            _: Option<&str>,
            _: &str,
        ) -> Result<CreatedWorktree, String> {
            Err("unused".into())
        }
        fn root_pane(&mut self, _: &str) -> Result<String, RootPaneError> {
            herdr_agent_pane(&self.0, None).ok_or_else(|| "no pane".to_string().into())
        }
        fn agent_pane(&mut self, _: &str, agent: &str) -> Result<String, RootPaneError> {
            herdr_agent_pane(&self.0, Some(agent)).ok_or_else(|| "no pane".to_string().into())
        }
        fn run_in_pane(&mut self, _: &str, _: &str) -> Result<(), String> {
            Err("unused".into())
        }
    }

    #[test]
    fn a_relaunch_types_into_the_labelled_pane_the_start_route_checked() {
        let worktree = Path::new("/w");
        // The labelled pane moved off index 0 (a pane swap).
        let mut host = Listed(json!({"result": {"panes": [
            {"pane_id": "w2:p2"},
            {"pane_id": "w2:p1", "label": "t12-claude"},
        ]}}));
        assert_eq!(
            host.reusable_pane("w2", "t12-claude", worktree),
            Ok(Reuse::Type("w2:p1".into()))
        );
        assert_eq!(host.agent_pane("w2", "t12-claude"), Ok("w2:p1".into()));
        // No pane carries the name (a dispatch from before labels): the root pane.
        let mut host = Listed(json!({"result": {"panes": [
            {"pane_id": "w2:p1"},
            {"pane_id": "w2:p2", "label": "dev server"},
        ]}}));
        assert_eq!(
            host.reusable_pane("w2", "t12-claude", worktree),
            Ok(Reuse::Type("w2:p1".into()))
        );
    }

    #[test]
    fn the_agent_pane_is_the_one_labelled_with_its_name_else_the_root_pane() {
        let list = json!({"result": {"type": "pane_list", "panes": [
            {"pane_id": "w2:p1", "cwd": "/w", "label": "dev server"},
            {"pane_id": "w2:p2", "cwd": "/w", "label": "t12-claude"},
            {"pane_id": "w2:p3", "cwd": "/w"},
        ]}});
        assert_eq!(
            herdr_agent_pane(&list, Some("t12-claude")),
            Some("w2:p2".into())
        );
        // A dispatch from before labels, or another task's name: the root pane.
        assert_eq!(
            herdr_agent_pane(&list, Some("t13-pi")),
            Some("w2:p1".into())
        );
        assert_eq!(herdr_agent_pane(&list, None), Some("w2:p1".into()));
        let empty = json!({"result": {"type": "pane_list", "panes": []}});
        assert_eq!(herdr_agent_pane(&empty, Some("t12-claude")), None);
    }

    #[test]
    fn herdr_pane_and_rename_answers_read_as_herdr_0_9_5_writes_them() {
        // `herdr pane get`, as Herdr 0.9.5 answered it after a server restart.
        let pane = json!({"id": "cli:pane:get", "result": {"type": "pane_info", "pane": {
            "agent": "claude", "agent_status": "idle",
            "cwd": "/private/tmp/w/repo/t12-claude", "label": "t12-claude",
            "pane_id": "w2:p1", "workspace_id": "w2"}}});
        assert_eq!(
            pane_anchor_of(&pane),
            PaneAnchor {
                label: Some("t12-claude".into()),
                cwd: Some("/private/tmp/w/repo/t12-claude".into()),
            }
        );
        let bare = json!({"result": {"pane": {"pane_id": "w2:p1", "label": ""}}});
        assert_eq!(pane_anchor_of(&bare), PaneAnchor::default());

        let error = |code: &str| {
            format!(r#"{{"error":{{"code":"{code}","message":"{code} happened"}}}}"#).into_bytes()
        };
        assert_eq!(rename_outcome(true, b""), Ok(()));
        for code in ["agent_name_taken", "agent_not_found"] {
            assert!(
                matches!(
                    rename_outcome(false, &error(code)),
                    Err(RenameError::Refused(_))
                ),
                "{code}"
            );
        }
        assert!(matches!(
            rename_outcome(false, &error("server_down")),
            Err(RenameError::Failed(_))
        ));
    }

    #[test]
    fn a_pane_is_labelled_only_after_its_agent_took_the_name() {
        let label_after = |named: Result<(), String>| {
            let mut labelled = 0;
            let result = anchor_named_pane(named, || {
                labelled += 1;
                Err("herdr: label failed".into())
            });
            (result, labelled)
        };
        assert_eq!(
            label_after(Ok(())),
            (Ok(()), 1),
            "a failed label is ignored"
        );
        for refusal in ["herdr: agent_name_taken", "timed out", "agent_not_found"] {
            assert_eq!(label_after(Err(refusal.into())), (Err(refusal.into()), 0));
        }

        // Each way the naming itself ends, through its real loop.
        let named = |answers: Vec<Rename>| {
            let mut answers = VecDeque::from(answers);
            let now = std::cell::Cell::new(Duration::ZERO);
            let result = rename_when_detected(
                || answers.pop_front().expect("answer"),
                || now.get(),
                |pause| now.set(now.get() + pause),
            );
            label_after(result).1
        };
        assert_eq!(
            named(vec![
                Rename::Undetected("no agent".into()),
                Rename::Final(Ok(()))
            ]),
            1
        );
        assert_eq!(
            named(vec![Rename::Final(Err("agent_name_taken".into()))]),
            0
        );
        let never: Vec<Rename> = (0..1000)
            .map(|_| Rename::Undetected("no agent".into()))
            .collect();
        assert_eq!(named(never), 0, "detection timed out");
    }
}
