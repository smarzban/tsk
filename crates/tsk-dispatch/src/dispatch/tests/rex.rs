//! Rex dispatch, tab movement, relaunch, reply, and cleanup tests.

use std::fs;
use std::path::{Path, PathBuf};
#[cfg(unix)]
use std::process::Command;
#[cfg(unix)]
use std::sync::atomic::Ordering;

use uuid::Uuid;

use crate::agents::AgentProfiles;
use crate::domain::{AgentHost, DomainState};
#[cfg(unix)]
use crate::domain::{ProvenanceOrigin, TaskScope};

#[cfg(unix)]
use super::super::launcher::is_own_launcher;
use super::super::*;
use super::kit::*;

/// A throwaway repository on `main` with one commit, under its own temp root.
#[cfg(unix)]
fn rex_repo(name: &str) -> (PathBuf, PathBuf) {
    let root = std::env::temp_dir().join(format!(
        "tsk-dispatch-rex-{name}-{}-{}",
        std::process::id(),
        SEQ.fetch_add(1, Ordering::Relaxed)
    ));
    let project = root.join("repo");
    fs::create_dir_all(&project).expect("mkdir");
    for args in [
        &["init", "-q", "-b", "main"][..],
        &[
            "-c",
            "user.email=t@t",
            "-c",
            "user.name=t",
            "commit",
            "-q",
            "--allow-empty",
            "-m",
            "init",
        ][..],
    ] {
        let output = Command::new("git")
            .arg("-C")
            .arg(&project)
            .args(args)
            .output()
            .expect("git");
        assert!(output.status.success(), "{args:?}: {output:?}");
    }
    (root, project)
}

#[cfg(unix)]
#[test]
fn an_unrecorded_rex_launch_closes_its_tab_and_takes_worktree_and_branch_back() {
    use std::os::unix::fs::PermissionsExt;
    let (path, profiles) = profiles();
    let (root, project) = rex_repo("unrecorded");
    // A stub `rex`: logs every call, opens a tab on `api call session.new_window`, and
    // lists it in its session.
    let stub = root.join("rex");
    fs::write(
        &stub,
        "#!/bin/sh\necho \"$*\" >> \"$(dirname \"$0\")/rex.log\"\n\
         case \"$1\" in api) printf '%s' '{\"window_id\":\"window:w\",\
         \"block_ids\":[\"block:b\"],\"revision\":1}' ;; \
         window) printf '%s' '{\"windows\":[{\"window_id\":\"window:w\"}]}' ;; esac\n",
    )
    .expect("stub");
    fs::set_permissions(&stub, fs::Permissions::from_mode(0o755)).expect("chmod");
    let mut state = DomainState::new();
    let id = state
        .create_assigned(
            "Rex rollback",
            None,
            TaskScope::Project {
                path: project.to_string_lossy().into_owned(),
            },
            ProvenanceOrigin::Manual,
            None,
            Some("implementer".into()),
        )
        .expect("task");
    state.assign_numbers_for_persistence();
    let mut host = SystemDispatchHost::in_state_dir(root.join("state"))
        .on(HostKind::Rex)
        .with_rex(&stub)
        .in_rex_session(Some("session:stub".into()));
    let result = run_with_host_base(
        &mut state,
        id,
        &profiles,
        false,
        HostKind::Rex,
        Some("main"),
        &mut host,
    )
    .expect("dispatch");
    // The tab opens in the session tsk runs in, without taking focus.
    assert_eq!(result.record.session, "session:stub/window:w");
    let worktree = PathBuf::from(&result.record.worktree);
    assert!(worktree.is_dir(), "{}", worktree.display());
    let opened = fs::read_to_string(root.join("rex.log")).expect("log");
    let window = opened
        .lines()
        .find(|line| line.contains("session.new_window"))
        .expect("a new tab");
    assert!(
        window.contains("\"session_id\":\"session:stub\""),
        "{window}"
    );
    assert!(window.contains("\"focus\":false"), "{window}");
    assert!(!opened.contains("session.create"), "{opened}");

    // The record save fails after the tab opened: the launch is taken back.
    let error = unrecorded(
        &mut host,
        &launch_of(&result),
        DispatchError::Store("disk full".into()),
    );
    assert!(!error.to_string().contains("left behind"), "{error}");
    assert!(!worktree.exists(), "the worktree is removed");
    let branches = Command::new("git")
        .arg("-C")
        .arg(&project)
        .args(["branch", "--list", &result.record.branch])
        .output()
        .expect("git");
    assert!(
        String::from_utf8_lossy(&branches.stdout).trim().is_empty(),
        "the branch is deleted"
    );
    let log = fs::read_to_string(root.join("rex.log")).expect("log");
    assert!(
        log.contains(
            "session.close_window {\"session_id\":\"session:stub\",\"window_id\":\"window:w\"}"
        ),
        "{log}"
    );
    assert!(!log.contains("session kill"), "only the tab closes: {log}");
    fs::remove_dir_all(root).expect("cleanup");
    fs::remove_dir_all(path).expect("cleanup");
}

/// The tab the stub opens for a dispatch, as the record keeps it.
#[cfg(unix)]
const STUB_TAB: &str = "session:stub/window:w";
/// The stub's log line for closing [`STUB_TAB`].
#[cfg(unix)]
const STUB_TAB_CLOSE: &str =
    "session.close_window {\"session_id\":\"session:stub\",\"window_id\":\"window:w\"}";

/// A stub `rex` in `root` answering from files beside it: `blocks.json` (`block ls`),
/// `status.json` (`program_status`), `process.json` (`process`, or `process-<block>.json`
/// for that block alone), `windows.json` (`window ls`); `session.new_window` opens tab
/// `window:w` with `block:b` (no block with `window-no-block`, no readable tab with
/// `window-unreadable`), and `session.close_window` fails with `kill-fails`. A dispatch from
/// before tabs: `session.create` opens
/// `session:stub` with `block:b`. A `<name>.next` file replaces `<name>.json` once it was
/// answered, so the next call sees a change. With a `gone` file, `block` calls say not
/// found; with `kill-fails`, `session kill` fails. `session.new_split` opens `block:c`
/// beside the anchor, fails with `split-fails`, or succeeds with an unreadable answer with
/// `split-unreadable`; `block.close` fails with `close-fails`.
/// `target.resolve` answers from `resolve.json`, else finds nothing (`resolve-missing`: a
/// Rex without the method); `session ls` answers from `sessions.json`. A session named in
/// `away` is one the tab moved out of: its tab and block lists are empty, and any other
/// call naming it finds nothing. `close-moves` makes the next `session.close_window` find
/// nothing, as if the tab moved just before; `process-moves` makes the next `process` call
/// find nothing and moves the tab out of `session:stub` (`away`).
/// Every call is logged to `rex.log`, one per line.
#[cfg(unix)]
pub(in crate::dispatch) fn rex_stub(root: &Path, label: &str) -> PathBuf {
    use std::os::unix::fs::PermissionsExt;
    let stub = root.join("rex");
    fs::write(
        &stub,
        "#!/bin/sh\ndir=\"$(dirname \"$0\")\"\nprintf '%s\\n' \"$*\" >> \"$dir/rex.log\"\n\
         serve() { cat \"$dir/$1.json\"; if [ -e \"$dir/$1.next\" ]; then \
         mv \"$dir/$1.next\" \"$dir/$1.json\"; fi; }\n\
         if [ -e \"$dir/away\" ]; then away=\"$(cat \"$dir/away\")\"; \
         case \"$*\" in *\"$away\"*) case \"$1 $2\" in \
         'window ls') printf '{\"session_id\":\"%s\",\"windows\":[]}' \"$away\"; exit 0 ;; \
         'block ls') printf '{\"blocks\":[]}'; exit 0 ;; \
         *) echo 'Error: target not found (status=404 code=not_found)' >&2; exit 3 ;; \
         esac ;; esac; fi\n\
         if [ -e \"$dir/gone\" ] && { [ \"$1\" = block ] || [ \"$1\" = window ]; }; then\n\
         echo 'Error: session target session:stub not found' >&2; exit 3\nfi\n\
         if [ -e \"$dir/kill-fails\" ] && [ \"$1 $2\" = 'session kill' ]; then\n\
         echo 'Error: server busy' >&2; exit 1\nfi\n\
         case \"$1 $2\" in\n\
         'api call') case \"$3\" in session.new_window) \
         if [ -e \"$dir/window-unreadable\" ]; then printf '{}'; exit 0; fi; \
         if [ -e \"$dir/window-no-block\" ]; then \
         printf '{\"window_id\":\"window:w\",\"block_ids\":[],\"revision\":1}'; exit 0; fi; \
         printf '{\"window_id\":\"window:w\",\"block_ids\":[\"block:b\"],\"revision\":1}' ;;\n\
         session.close_window) if [ -e \"$dir/kill-fails\" ]; then \
         echo 'Error: server busy' >&2; exit 1; fi; if [ -e \"$dir/close-moves\" ]; then \
         rm \"$dir/close-moves\"; echo 'Error: window not found (code=not_found)' >&2; exit 3; \
         fi; printf '{\"revision\":4}' ;;\n\
         target.resolve) if [ -e \"$dir/resolve-missing\" ]; then echo \
         'Error: no handler for method (status=404 code=method_not_found)' >&2; exit 3; fi; \
         if [ -e \"$dir/resolve.json\" ]; then serve resolve; else \
         q=\"$(printf '%s' \"$4\" | sed 's/.*\"queries\":\\[\"\\([^\"]*\\)\".*/\\1/')\"; \
         printf '{\"results\":[{\"query\":\"%s\",\"status\":\"not_found\"}]}' \"$q\"; fi ;;\n\
         session.new_split) if [ -e \"$dir/split-fails\" ]; then \
         echo 'Error: server busy' >&2; exit 1; fi; \
         if [ -e \"$dir/split-unreadable\" ]; then printf 'not json'; exit 0; fi; printf '%s' \
         '{\"anchor_id\":\"block:b\",\"block_ids\":[\"block:c\"],\"split_ids\":[\"split:s\"],\
         \"revision\":2}' ;;\n\
         block.close) if [ -e \"$dir/close-fails\" ]; then \
         echo 'Error: server busy' >&2; exit 1; fi; printf '{\"block_id\":\"block:b\",\"revision\":3}' ;;\n\
         *) printf '{}' ;; esac ;;\n\
         'block ls') serve blocks ;;\n\
         'window ls') serve windows ;;\n\
         'session ls') serve sessions ;;\n\
         'block call') case \"$7\" in program_status) serve status ;;\n\
         process) if [ -e \"$dir/process-moves\" ]; then rm \"$dir/process-moves\"; \
         printf 'session:stub' > \"$dir/away\"; \
         echo 'Error: block target not found' >&2; exit 3; fi; \
         if [ -e \"$dir/process-$6.json\" ]; then cat \"$dir/process-$6.json\"; \
         else serve process; fi ;; *) printf '{}' ;; esac ;;\n\
         esac\n",
    )
    .expect("stub");
    fs::set_permissions(&stub, fs::Permissions::from_mode(0o755)).expect("chmod");
    fs::write(
        root.join("blocks.json"),
        serde_json::json!({"blocks": [
            {"block_id": "block:b", "label": label, "window_id": "window:w"},
        ]})
        .to_string(),
    )
    .expect("blocks");
    fs::write(
        root.join("windows.json"),
        serde_json::json!({"session_id": "session:stub", "windows": [{"window_id": "window:w"}]})
            .to_string(),
    )
    .expect("windows");
    rex_reports(root, &[], "2.1.318", None);
    stub
}

/// What the stub's block runs: `foreground` in `cwd`, with these program_status states
/// reported by it.
#[cfg(unix)]
pub(in crate::dispatch) fn rex_reports(
    root: &Path,
    states: &[&str],
    foreground: &str,
    cwd: Option<&Path>,
) {
    let records = states
        .iter()
        .map(|state| serde_json::json!({"state": state, "owner": {"pid": 42, "name": foreground}}))
        .collect::<Vec<_>>();
    fs::write(
        root.join("status.json"),
        serde_json::json!({ "records": records }).to_string(),
    )
    .expect("status");
    let process = if foreground.is_empty() {
        serde_json::json!({"last_exit": {"code": 1}, "child": null, "foreground": null})
    } else {
        serde_json::json!({
            "last_exit": null,
            "foreground": {"pid": 42, "name": foreground, "cwd": cwd.map(Path::to_string_lossy)},
        })
    };
    fs::write(root.join("process.json"), process.to_string()).expect("process");
}

/// A task in a real repository dispatched into the stub Rex: state, id, the host, its root.
#[cfg(unix)]
fn rex_dispatched(name: &str, profiles: &AgentProfiles) -> RexDispatched {
    rex_dispatched_from(
        name,
        profiles,
        rex::RexHere {
            block: None,
            session: Some("session:stub".into()),
        },
        |_| {},
    )
    .map_err(|(error, _)| error.to_string())
    .expect("dispatch")
}

/// A Rex dispatch in a stub: state, id, the host, its root, the project.
#[cfg(unix)]
type RexDispatched = (DomainState, Uuid, SystemDispatchHost, PathBuf, PathBuf);

/// [`rex_dispatched`] from the Rex terminal `here`, with `setup` run on the stub's root
/// before the dispatch.
#[cfg(unix)]
fn rex_dispatched_from(
    name: &str,
    profiles: &AgentProfiles,
    here: rex::RexHere,
    setup: impl FnOnce(&Path),
) -> Result<RexDispatched, (DispatchError, PathBuf)> {
    let (root, project) = rex_repo(name);
    let mut state = DomainState::new();
    let id = state
        .create_assigned(
            "Rex parity",
            None,
            TaskScope::Project {
                path: project.to_string_lossy().into_owned(),
            },
            ProvenanceOrigin::Manual,
            None,
            Some("implementer".into()),
        )
        .expect("task");
    state.assign_numbers_for_persistence();
    let number = state.get(id).and_then(|task| task.number).expect("number");
    let stub = rex_stub(&root, &format!("t{number}-implementer"));
    setup(&root);
    let mut host = SystemDispatchHost::in_state_dir(root.join("state"))
        .on(HostKind::Rex)
        .with_rex(&stub)
        .in_rex(here);
    match run_with_host_base(
        &mut state,
        id,
        profiles,
        false,
        HostKind::Rex,
        Some("main"),
        &mut host,
    ) {
        Ok(_) => Ok((state, id, host, root, project)),
        Err(error) => Err((error, root)),
    }
}

/// Move the stub's tab out of `session:stub` into `session:there`, as
/// `rex window move --to` does: ids and labels stay.
#[cfg(unix)]
fn rex_move_tab(root: &Path) {
    fs::write(root.join("away"), "session:stub").expect("away");
    fs::write(
        root.join("resolve.json"),
        serde_json::json!({"results": [{"query": "window:w", "status": "resolved", "target": {
            "kind": "window", "session_id": "session:there", "window_id": "window:w",
        }}]})
        .to_string(),
    )
    .expect("resolve");
}

#[cfg(unix)]
fn rex_log(root: &Path) -> String {
    fs::read_to_string(root.join("rex.log")).unwrap_or_default()
}

#[cfg(unix)]
#[test]
fn a_reply_reaches_a_rex_agent_by_its_block_label_and_never_a_blocked_or_silent_one() {
    let (path, profiles) = profiles();
    let (state, id, mut host, root, _) = rex_dispatched("reply", &profiles);
    let task = state.get(id).expect("task").clone();
    let session_create = rex_log(&root);
    assert!(
        session_create.contains("\"exit\":{\"on_completion\":false}"),
        "the block stays open after the agent exits: {session_create}"
    );

    // Working: the route finds the agent by its block label, and the reply is pasted, then
    // submitted.
    rex_reports(&root, &["working"], "2.1.318", None);
    let (route, check) = start_route_checked(&task, "you", HostKind::Rex, &mut host);
    assert_eq!(route, StartRoute::Plain);
    assert!(
        matches!(&check, AgentCheck::Running { name: Some(_), .. }),
        "{check:?}"
    );
    fs::write(root.join("rex.log"), "").expect("log");
    let delivery = deliver_reply(&task, &check, "unblocked", Some("yes\nand more"), &mut host);
    assert_eq!(delivery, Some(Delivery::Sent));
    let log = rex_log(&root);
    assert!(log.contains("api call block.event"), "{log}");
    assert!(log.contains("\"type\":\"paste\""), "{log}");
    assert!(
        log.contains("yes\\nand more"),
        "one paste keeps the lines: {log}"
    );
    assert!(
        log.contains("send-key -s session:stub -b block:b enter"),
        "{log}"
    );

    // Blocked on a prompt: nothing is typed.
    rex_reports(&root, &["blocked"], "2.1.318", None);
    fs::write(root.join("rex.log"), "").expect("log");
    let delivery = deliver_reply(&task, &check, "unblocked", Some("yes"), &mut host);
    assert_eq!(delivery, Some(Delivery::AgentWaiting));
    assert!(!rex_log(&root).contains("block.event"));

    // No report (a first-run dialog, or a program that never reports): nothing is typed.
    rex_reports(&root, &[], "2.1.318", None);
    fs::write(root.join("rex.log"), "").expect("log");
    let delivery = deliver_reply(&task, &check, "unblocked", Some("yes"), &mut host);
    assert!(
        matches!(&delivery, Some(Delivery::Unreachable(reason)) if reason.contains("has not reported")),
        "{delivery:?}"
    );
    assert!(!rex_log(&root).contains("block.event"));

    // Another agent took the block over (its label changed): not in its pane.
    fs::write(
        root.join("blocks.json"),
        r#"{"blocks":[{"block_id":"block:b","label":"t99-other","window_id":"window:w"}]}"#,
    )
    .expect("blocks");
    rex_reports(&root, &["idle"], "2.1.318", None);
    let delivery = deliver_reply(&task, &check, "unblocked", Some("yes"), &mut host);
    assert_eq!(delivery, Some(Delivery::NotInPane));

    // The session is gone: the agent is gone.
    fs::write(root.join("gone"), "").expect("gone");
    let (route, _) = start_route_checked(&task, "you", HostKind::Rex, &mut host);
    assert!(matches!(route, StartRoute::AgentGone { .. }), "{route:?}");
    fs::remove_dir_all(root).expect("cleanup");
    fs::remove_dir_all(path).expect("cleanup");
}

#[cfg(unix)]
#[test]
fn rex_cleanup_closes_the_tab_and_removes_a_registered_worktree_and_merged_branch() {
    let (path, profiles) = profiles();
    let (mut state, id, mut host, root, project) = rex_dispatched("clean", &profiles);
    let record = state.get(id).unwrap().dispatch.clone().unwrap();
    let worktree = PathBuf::from(&record.worktree);

    // Uncommitted work refuses, and the session stays.
    fs::write(worktree.join("wip.txt"), "work").expect("wip");
    let error = clean_with_host(&mut state, id, HostKind::Rex, &mut host).expect_err("dirty");
    assert_eq!(error, CleanupError::DirtyWorktree);
    assert!(!rex_log(&root).contains("session kill"));
    fs::remove_file(worktree.join("wip.txt")).expect("rm");

    let result = clean_with_host(&mut state, id, HostKind::Rex, &mut host).expect("clean");
    assert!(
        rex_log(&root).contains(STUB_TAB_CLOSE),
        "{}",
        rex_log(&root)
    );
    assert!(
        !rex_log(&root).contains("session kill"),
        "only the tab closes"
    );
    assert!(!worktree.exists(), "the worktree is removed");
    assert_eq!(result.workspace, WorkspaceCleanup::Removed);
    assert_eq!(result.branch, BranchCleanup::Removed, "{result:?}");
    let branches = Command::new("git")
        .arg("-C")
        .arg(&project)
        .args(["branch", "--list", &record.branch])
        .output()
        .expect("git");
    assert!(String::from_utf8_lossy(&branches.stdout).trim().is_empty());
    assert!(state.get(id).unwrap().dispatch.as_ref().unwrap().cleaned);
    fs::remove_dir_all(root).expect("cleanup");
    fs::remove_dir_all(path).expect("cleanup");
}

#[cfg(unix)]
#[test]
fn rex_cleanup_keeps_an_unmerged_branch_and_converges_a_missing_worktree() {
    let (path, profiles) = profiles();
    let (mut state, id, mut host, root, project) = rex_dispatched("unmerged", &profiles);
    let record = state.get(id).unwrap().dispatch.clone().unwrap();
    let worktree = PathBuf::from(&record.worktree);
    let commit = Command::new("git")
        .arg("-C")
        .arg(&worktree)
        .args([
            "-c",
            "user.email=t@t",
            "-c",
            "user.name=t",
            "commit",
            "-q",
            "--allow-empty",
            "-m",
            "work",
        ])
        .output()
        .expect("git");
    assert!(commit.status.success(), "{commit:?}");
    let result = clean_with_host(&mut state, id, HostKind::Rex, &mut host).expect("clean");
    assert_eq!(
        result.branch,
        BranchCleanup::Kept,
        "an unmerged branch stays"
    );
    assert!(!worktree.exists());

    // A second dispatch whose worktree went by hand: cleanup converges, closing the session.
    let (mut state, id, mut host, root2, _) = rex_dispatched("missing", &profiles);
    let record = state.get(id).unwrap().dispatch.clone().unwrap();
    let removed = Command::new("git")
        .arg("-C")
        .arg(root2.join("repo"))
        .args(["worktree", "remove", &record.worktree])
        .output()
        .expect("git");
    assert!(removed.status.success(), "{removed:?}");
    let result = clean_with_host(&mut state, id, HostKind::Rex, &mut host).expect("clean");
    assert_eq!(result.worktree, WorktreeCleanup::Missing);
    assert_eq!(result.workspace, WorkspaceCleanup::Removed);
    assert!(
        rex_log(&root2).contains(STUB_TAB_CLOSE),
        "{}",
        rex_log(&root2)
    );
    assert!(
        !rex_log(&root2).contains("session kill"),
        "only the tab closes"
    );
    let _ = project;
    fs::remove_dir_all(root).expect("cleanup");
    fs::remove_dir_all(root2).expect("cleanup");
    fs::remove_dir_all(path).expect("cleanup");
}

#[cfg(unix)]
#[test]
fn rex_relaunch_reuses_a_restarted_shell_and_refuses_a_busy_block_by_the_agents_name() {
    let (path, profiles) = profiles();
    let (mut state, id, mut host, root, _) = rex_dispatched("relaunch", &profiles);
    let number = state.get(id).and_then(|task| task.number).expect("number");
    let worktree = PathBuf::from(&state.get(id).unwrap().dispatch.clone().unwrap().worktree);

    // A server restart left a bare shell in the worktree: the launch line is typed there.
    rex_reports(&root, &[], "zsh", Some(&worktree));
    fs::write(root.join("rex.log"), "").expect("log");
    let result =
        run_with_host(&mut state, id, &profiles, true, HostKind::Rex, &mut host).expect("relaunch");
    assert_eq!(result.record.session, STUB_TAB);
    let log = rex_log(&root);
    assert!(log.contains("session.set_block_label"), "{log}");
    assert!(log.contains(&format!("t{number}-implementer")), "{log}");
    assert!(log.contains("write {\"data\":\"/bin/sh \\\""), "{log}");
    assert!(!log.contains("session.create"), "{log}");

    // A shell somewhere else is not the agent's: nothing launches.
    rex_reports(&root, &[], "zsh", Some(Path::new("/")));
    fs::write(root.join("rex.log"), "").expect("log");
    let error = run_with_host(&mut state, id, &profiles, true, HostKind::Rex, &mut host)
        .expect_err("refused");
    assert!(error.to_string().contains("not in the worktree"), "{error}");
    assert!(!rex_log(&root).contains("write"));

    // The agent still runs under Rex's `login` wrapper: refused by the agent's name, never
    // the wrapper's, and nothing launches.
    rex_reports(&root, &[], "login", Some(&worktree));
    fs::write(root.join("rex.log"), "").expect("log");
    let error = run_with_host(&mut state, id, &profiles, true, HostKind::Rex, &mut host)
        .expect_err("refused");
    let said = error.to_string();
    assert!(
        said.contains(&format!(
            "t{number}-implementer still runs in rex tab {STUB_TAB}"
        )),
        "{said}"
    );
    assert!(!said.contains("login"), "{said}");
    let log = rex_log(&root);
    assert!(
        !log.contains("new_split") && !log.contains("session kill"),
        "{log}"
    );
    assert!(
        !log.contains("session.create") && !log.contains("write"),
        "{log}"
    );
    fs::remove_dir_all(root).expect("cleanup");
    fs::remove_dir_all(path).expect("cleanup");
}

#[cfg(unix)]
#[test]
fn rex_relaunch_replaces_only_the_exited_agent_block_and_keeps_the_session() {
    let (path, profiles) = profiles();
    let (mut state, id, mut host, root, _) = rex_dispatched("replace", &profiles);
    let number = state.get(id).and_then(|task| task.number).expect("number");
    let agent = format!("t{number}-implementer");
    let worktree = PathBuf::from(&state.get(id).unwrap().dispatch.clone().unwrap().worktree);
    // The user split the session: a dev server runs beside the agent, which exited.
    fs::write(
        root.join("blocks.json"),
        serde_json::json!({"blocks": [
            {"block_id": "block:b", "label": agent, "window_id": "window:w"},
            {"block_id": "block:x", "label": "dev server", "window_id": "window:w"},
        ]})
        .to_string(),
    )
    .expect("blocks");
    rex_reports(&root, &[], "", None);
    fs::write(root.join("rex.log"), "").expect("log");

    let result =
        run_with_host(&mut state, id, &profiles, true, HostKind::Rex, &mut host).expect("relaunch");
    assert_eq!(result.record.session, STUB_TAB, "the session is kept");
    assert_eq!(result.warning, None);
    let log = rex_log(&root);
    assert!(!log.contains("session kill"), "{log}");
    assert!(!log.contains("session.create"), "{log}");
    assert!(
        !log.contains("block:x"),
        "the other block is untouched: {log}"
    );
    let split = log
        .lines()
        .find(|line| line.contains("session.new_split"))
        .expect("a new block");
    assert!(split.contains("\"anchor_id\":\"block:b\""), "{split}");
    assert!(split.contains("\"session_id\":\"session:stub\""), "{split}");
    assert!(split.contains(&format!("\"label\":\"{agent}\"")), "{split}");
    assert!(split.contains("\"shell\":\"none\""), "{split}");
    assert!(split.contains("\"focus\":false"), "{split}");
    assert!(
        split.contains(&format!("\"cwd\":\"{}\"", worktree.display())),
        "{split}"
    );
    // The new block runs exactly the launcher, as a new session's block does.
    let shared = host.launcher_path(STUB_TAB).expect("launcher");
    let launchers = fs::read_dir(shared.parent().expect("launchers")).expect("launchers");
    let launchers: Vec<_> = launchers
        .map(|entry| entry.expect("entry").path())
        .filter(|launcher| {
            is_own_launcher(&launcher.file_name().unwrap().to_string_lossy(), STUB_TAB)
        })
        .collect();
    let [launcher] = &launchers[..] else {
        panic!("one launcher, its own: {launchers:?}");
    };
    let command = serde_json::json!(["/bin/sh", launcher.to_string_lossy()]).to_string();
    assert!(
        split.contains(&format!("\"command\":{command}")),
        "{command} in {split}"
    );
    // The dead block gives up the agent label before the new one opens, then closes.
    let unlabel = log.find("\"label\":\"exited agent\"").expect("unlabelled");
    let opened = log.find("session.new_split").expect("split");
    let closed = log
        .find("block.close {\"block_id\":\"block:b\",\"session_id\":\"session:stub\"}")
        .expect("closed");
    assert!(unlabel < opened && opened < closed, "{log}");
    assert_eq!(log.matches("block.close").count(), 1, "{log}");
    assert!(worktree.is_dir(), "the worktree is kept");

    // Rex now holds the new agent block beside the user's: a further relaunch finds it
    // running and refuses, and never splits again.
    let agent_blocks = |entries: &[(&str, &str)]| {
        let blocks = entries
            .iter()
            .map(|(id, label)| serde_json::json!({"block_id": id, "label": label, "window_id": "window:w"}))
            .collect::<Vec<_>>();
        fs::write(
            root.join("blocks.json"),
            serde_json::json!({ "blocks": blocks }).to_string(),
        )
        .expect("blocks");
    };
    agent_blocks(&[("block:x", "dev server"), ("block:c", &agent)]);
    rex_reports(&root, &[], "login", Some(&worktree));
    fs::write(root.join("rex.log"), "").expect("log");
    assert_eq!(
        host.agent_pane(STUB_TAB, &agent),
        Ok("session:stub/block:c".into())
    );
    let error = run_with_host(&mut state, id, &profiles, true, HostKind::Rex, &mut host)
        .expect_err("the new agent runs");
    assert!(
        error.to_string().contains(&format!("{agent} still runs")),
        "{error}"
    );
    assert!(!rex_log(&root).contains("new_split"), "{}", rex_log(&root));
    agent_blocks(&[("block:b", &agent), ("block:x", "dev server")]);
    rex_reports(&root, &[], "", None);

    // The new block does not open: nothing closes, the label goes back, and the relaunch
    // fails without touching the record.
    fs::write(root.join("split-fails"), "").expect("marker");
    fs::write(root.join("rex.log"), "").expect("log");
    let before = state.get(id).unwrap().dispatch.clone();
    let error = run_with_host(&mut state, id, &profiles, true, HostKind::Rex, &mut host)
        .expect_err("refused");
    assert!(error.to_string().contains("server busy"), "{error}");
    let log = rex_log(&root);
    assert!(
        !log.contains("block.close") && !log.contains("session kill"),
        "{log}"
    );
    let restore = log
        .lines()
        .rfind(|line| line.contains("session.set_block_label"))
        .expect("relabelled");
    assert!(
        restore.contains(&format!("\"label\":\"{agent}\"")),
        "{restore}"
    );
    assert_eq!(state.get(id).unwrap().dispatch, before);
    fs::remove_file(root.join("split-fails")).expect("marker");

    // Rex says the split worked but its answer names no block: a new agent may run under
    // the label, so the dead block keeps its non-agent label, nothing closes, and the
    // relaunch fails without touching the record.
    fs::write(root.join("split-unreadable"), "").expect("marker");
    fs::write(root.join("rex.log"), "").expect("log");
    let error = run_with_host(&mut state, id, &profiles, true, HostKind::Rex, &mut host)
        .expect_err("refused");
    assert!(error.to_string().contains("may have opened"), "{error}");
    let log = rex_log(&root);
    assert!(
        !log.contains("block.close") && !log.contains("session kill"),
        "{log}"
    );
    let last_label = log
        .lines()
        .rfind(|line| line.contains("session.set_block_label"))
        .expect("unlabelled");
    assert!(
        last_label.contains("\"label\":\"exited agent\""),
        "{last_label}"
    );
    assert_eq!(state.get(id).unwrap().dispatch, before);
    fs::remove_file(root.join("split-unreadable")).expect("marker");

    // The dead block does not close: the new agent runs, and the launch says what stayed.
    fs::write(root.join("close-fails"), "").expect("marker");
    let result =
        run_with_host(&mut state, id, &profiles, true, HostKind::Rex, &mut host).expect("relaunch");
    assert_eq!(result.record.session, STUB_TAB);
    let warning = result.warning.expect("a note");
    assert!(
        warning.contains("session:stub/block:b stays open"),
        "{warning}"
    );

    // The dead block stayed, relabelled: only the new block is the agent, so a further
    // relaunch finds it running and refuses, and never splits again.
    agent_blocks(&[
        ("block:b", "exited agent"),
        ("block:x", "dev server"),
        ("block:c", &agent),
    ]);
    rex_reports(&root, &[], "login", Some(&worktree));
    fs::write(root.join("rex.log"), "").expect("log");
    assert_eq!(
        host.agent_pane(STUB_TAB, &agent),
        Ok("session:stub/block:c".into())
    );
    let error = run_with_host(&mut state, id, &profiles, true, HostKind::Rex, &mut host)
        .expect_err("the new agent runs");
    assert!(
        error.to_string().contains(&format!("{agent} still runs")),
        "{error}"
    );
    assert!(!rex_log(&root).contains("new_split"), "{}", rex_log(&root));
    assert!(!rex_log(&root).contains("block:b"), "{}", rex_log(&root));
    fs::remove_dir_all(root).expect("cleanup");
    fs::remove_dir_all(path).expect("cleanup");
}

#[cfg(unix)]
#[test]
fn a_rex_relaunch_adds_an_agent_block_when_its_own_was_closed_and_only_shells_are_left() {
    let (path, profiles) = profiles();
    let (mut state, id, mut host, root, _) = rex_dispatched("closed", &profiles);
    let number = state.get(id).and_then(|task| task.number).expect("number");
    let agent = format!("t{number}-implementer");
    let worktree = PathBuf::from(&state.get(id).unwrap().dispatch.clone().unwrap().worktree);
    let blocks = |entries: &[(&str, &str)]| {
        let blocks = entries
            .iter()
            .map(|(id, label)| serde_json::json!({"block_id": id, "label": label, "window_id": "window:w"}))
            .collect::<Vec<_>>();
        fs::write(
            root.join("blocks.json"),
            serde_json::json!({ "blocks": blocks }).to_string(),
        )
        .expect("blocks");
    };
    let runs = |block: &str, foreground: &str| {
        let process = if foreground.is_empty() {
            serde_json::json!({"last_exit": {"code": 0}, "child": null, "foreground": null})
        } else {
            serde_json::json!({"last_exit": null, "foreground": {"pid": 7, "name": foreground, "argv0": foreground, "cwd": "/"}})
        };
        fs::write(
            root.join(format!("process-{block}.json")),
            process.to_string(),
        )
        .expect("process");
    };

    // The agent's block was closed; the user's split holds a shell in their home, another
    // an exited program. Nothing could be the agent: it is gone.
    blocks(&[("block:x", "zsh"), ("block:y", "")]);
    // A bare shell as Rex reports it: its `login` wrapper is the block's own program.
    fs::write(
        root.join("process-block:x.json"),
        serde_json::json!({
            "last_exit": null,
            "child": {"pid": 3, "name": "login"},
            "ancestors": [{"pid": 3, "name": "login"}],
            "foreground": {"pid": 6, "name": "zsh", "argv0": "-zsh", "cwd": "/Users/u"},
        })
        .to_string(),
    )
    .expect("process");
    runs("block:y", "");
    let task = state.get(id).expect("task").clone();
    let (route, _) = start_route_checked(&task, "you", HostKind::Rex, &mut host);
    assert_eq!(
        route,
        StartRoute::AgentGone {
            assignee: "implementer".into()
        }
    );

    // A relaunch opens one new agent block in the same session and touches nothing else.
    let before = task.dispatch.clone().expect("record");
    fs::write(root.join("rex.log"), "").expect("log");
    let result =
        run_with_host(&mut state, id, &profiles, true, HostKind::Rex, &mut host).expect("relaunch");
    assert_eq!(result.record.session, before.session, "the session is kept");
    assert_eq!(result.record.worktree, before.worktree);
    assert_eq!(result.warning, None);
    let log = rex_log(&root);
    assert_eq!(log.matches("session.new_split").count(), 1, "{log}");
    let split = log
        .lines()
        .find(|line| line.contains("session.new_split"))
        .expect("a new block");
    assert!(split.contains("\"session_id\":\"session:stub\""), "{split}");
    assert!(split.contains("\"anchor_id\":\"block:x\""), "{split}");
    assert!(split.contains(&format!("\"label\":\"{agent}\"")), "{split}");
    assert!(
        split.contains(&format!("\"cwd\":\"{}\"", worktree.display())),
        "{split}"
    );
    for untouched in [
        "block.close",
        "set_block_label",
        "session kill",
        "session.create",
        "write",
    ] {
        assert!(!log.contains(untouched), "{untouched}: {log}");
    }

    // The new agent block runs: a further relaunch refuses by its name and never splits.
    blocks(&[("block:x", "zsh"), ("block:y", ""), ("block:c", &agent)]);
    runs("block:c", "login");
    fs::write(root.join("rex.log"), "").expect("log");
    let error = run_with_host(&mut state, id, &profiles, true, HostKind::Rex, &mut host)
        .expect_err("the new agent runs");
    assert!(
        error.to_string().contains(&format!("{agent} still runs")),
        "{error}"
    );
    assert!(!rex_log(&root).contains("new_split"), "{}", rex_log(&root));

    // A Rex answer naming no block: one may run, so the relaunch fails, records nothing,
    // and closes nothing.
    blocks(&[("block:x", "zsh")]);
    fs::write(root.join("split-unreadable"), "").expect("marker");
    fs::write(root.join("rex.log"), "").expect("log");
    let before = state.get(id).unwrap().dispatch.clone();
    let error = run_with_host(&mut state, id, &profiles, true, HostKind::Rex, &mut host)
        .expect_err("refused");
    assert!(error.to_string().contains("may have opened"), "{error}");
    assert!(
        !rex_log(&root).contains("block.close"),
        "{}",
        rex_log(&root)
    );
    assert_eq!(state.get(id).unwrap().dispatch, before);
    fs::remove_file(root.join("split-unreadable")).expect("marker");

    // A block running something else may be the agent renamed: the start is plain, and a
    // relaunch refuses naming that block and its program, launching nothing.
    blocks(&[("block:x", "zsh"), ("block:z", "scratch")]);
    runs("block:z", "sleep");
    let task = state.get(id).expect("task").clone();
    let (route, check) = start_route_checked(&task, "you", HostKind::Rex, &mut host);
    assert_eq!(route, StartRoute::Plain);
    assert!(matches!(check, AgentCheck::Unreachable { .. }), "{check:?}");
    fs::write(root.join("rex.log"), "").expect("log");
    let error = run_with_host(&mut state, id, &profiles, true, HostKind::Rex, &mut host)
        .expect_err("refused");
    let said = error.to_string();
    assert!(said.contains("block scratch runs sleep"), "{said}");
    assert!(said.contains("close that block to relaunch"), "{said}");
    let log = rex_log(&root);
    for untouched in ["new_split", "block.close", "session kill", "session.create"] {
        assert!(!log.contains(untouched), "{untouched}: {log}");
    }

    // A renamed block whose shell sits over another program (an agent that spawned a
    // shell, or the launcher's login shell): the block's own program may be the agent, so
    // the start is plain and a relaunch refuses naming it.
    let login = serde_json::json!({"pid": 3, "name": "login"});
    let claude = serde_json::json!({"pid": 4, "name": "claude"});
    for (process, program) in [
        // An agent that spawned a shell, under Rex's login wrapper.
        (
            serde_json::json!({
                "child": login, "ancestors": [login, claude],
                "foreground": {"pid": 6, "name": "zsh", "argv0": "zsh", "cwd": "/"},
            }),
            "claude",
        ),
        // The same, as a Rex that names only the block's own program reports it.
        (
            serde_json::json!({
                "child": claude, "foreground": {"pid": 6, "name": "zsh", "cwd": "/"},
            }),
            "claude",
        ),
        // The launcher's login shell, the moment before it starts the agent.
        (
            serde_json::json!({
                "child": login, "ancestors": [login],
                "foreground": {"pid": 6, "name": "zsh", "argv0": "/bin/zsh", "cwd": "/"},
            }),
            "zsh",
        ),
    ] {
        blocks(&[("block:x", "zsh"), ("block:z", "renamed")]);
        fs::write(root.join("process-block:z.json"), process.to_string()).expect("process");
        let task = state.get(id).expect("task").clone();
        let (route, check) = start_route_checked(&task, "you", HostKind::Rex, &mut host);
        assert_eq!(route, StartRoute::Plain, "{program}");
        assert!(matches!(check, AgentCheck::Unreachable { .. }), "{check:?}");
        fs::write(root.join("rex.log"), "").expect("log");
        let error = run_with_host(&mut state, id, &profiles, true, HostKind::Rex, &mut host)
            .expect_err("refused");
        assert!(
            error
                .to_string()
                .contains(&format!("block renamed runs {program}")),
            "{error}"
        );
        assert!(!rex_log(&root).contains("new_split"), "{}", rex_log(&root));
    }

    // Rex cannot say what a leftover block runs: it may be the agent, so nothing launches.
    blocks(&[("block:x", "zsh"), ("block:z", "unknown")]);
    fs::write(root.join("process-block:z.json"), "not json").expect("process");
    let task = state.get(id).expect("task").clone();
    let (route, check) = start_route_checked(&task, "you", HostKind::Rex, &mut host);
    assert_eq!(route, StartRoute::Plain);
    assert!(matches!(check, AgentCheck::Unreachable { .. }), "{check:?}");
    fs::write(root.join("rex.log"), "").expect("log");
    run_with_host(&mut state, id, &profiles, true, HostKind::Rex, &mut host).expect_err("refused");
    let log = rex_log(&root);
    assert!(
        !log.contains("new_split") && !log.contains("new_window"),
        "{log}"
    );

    // A tab with no block left is gone: a relaunch opens a new tab in the same session.
    blocks(&[]);
    let task = state.get(id).expect("task").clone();
    let (route, _) = start_route_checked(&task, "you", HostKind::Rex, &mut host);
    assert!(matches!(route, StartRoute::AgentGone { .. }), "{route:?}");
    fs::write(root.join("rex.log"), "").expect("log");
    run_with_host(&mut state, id, &profiles, true, HostKind::Rex, &mut host).expect("relaunch");
    let log = rex_log(&root);
    assert!(log.contains("session.new_window"), "{log}");
    assert!(!log.contains("session.create"), "{log}");
    fs::remove_dir_all(root).expect("cleanup");
    fs::remove_dir_all(path).expect("cleanup");
}

/// Point the stub's blocks at `entries` (`(block, label, window)`) and its session at
/// `windows`.
#[cfg(unix)]
fn rex_layout(root: &Path, windows: &[&str], entries: &[(&str, &str, &str)]) {
    let blocks = entries
        .iter()
        .map(|(id, label, window)| {
            serde_json::json!({"block_id": id, "label": label, "window_id": window})
        })
        .collect::<Vec<_>>();
    fs::write(
        root.join("blocks.json"),
        serde_json::json!({ "blocks": blocks }).to_string(),
    )
    .expect("blocks");
    let windows = windows
        .iter()
        .map(|window| serde_json::json!({ "window_id": window }))
        .collect::<Vec<_>>();
    fs::write(
        root.join("windows.json"),
        serde_json::json!({ "windows": windows }).to_string(),
    )
    .expect("windows");
}

/// What `block`'s `process` answers in the stub: `foreground` as the block's own program, or
/// nothing (an exited program) when empty.
#[cfg(unix)]
fn rex_block_runs(root: &Path, block: &str, foreground: &str) {
    let process = if foreground.is_empty() {
        serde_json::json!({"last_exit": {"code": 0}, "child": null, "foreground": null})
    } else {
        let program =
            serde_json::json!({"pid": 7, "name": foreground, "argv0": foreground, "cwd": "/"});
        serde_json::json!({"last_exit": null, "child": program, "foreground": program})
    };
    fs::write(
        root.join(format!("process-{block}.json")),
        process.to_string(),
    )
    .expect("process");
}

#[cfg(unix)]
#[test]
fn a_rex_tab_is_judged_by_its_own_blocks_never_the_rest_of_the_session() {
    let (path, profiles) = profiles();
    let (mut state, id, mut host, root, _) = rex_dispatched("tab-scope", &profiles);
    let number = state.get(id).and_then(|task| task.number).expect("number");
    let agent = format!("t{number}-implementer");
    // The user's own tab runs a dev server; the task's tab holds only a shell, its agent
    // block closed.
    rex_layout(
        &root,
        &["window:mine", "window:w"],
        &[
            ("block:dev", "dev server", "window:mine"),
            ("block:x", "zsh", "window:w"),
        ],
    );
    rex_block_runs(&root, "block:dev", "node");
    rex_block_runs(&root, "block:x", "-zsh");
    let task = state.get(id).expect("task").clone();
    let (route, _) = start_route_checked(&task, "you", HostKind::Rex, &mut host);
    assert!(matches!(route, StartRoute::AgentGone { .. }), "{route:?}");
    fs::write(root.join("rex.log"), "").expect("log");
    let result =
        run_with_host(&mut state, id, &profiles, true, HostKind::Rex, &mut host).expect("relaunch");
    assert_eq!(result.record.session, STUB_TAB);
    let log = rex_log(&root);
    let split = log
        .lines()
        .find(|line| line.contains("session.new_split"))
        .expect("a new block in the tab");
    assert!(split.contains("\"anchor_id\":\"block:x\""), "{split}");
    assert!(
        !log.contains("block:dev"),
        "the user's tab is never asked: {log}"
    );

    // The agent's block in the user's other tab is not this tab's agent either.
    rex_layout(
        &root,
        &["window:mine", "window:w"],
        &[
            ("block:old", &agent, "window:mine"),
            ("block:x", "zsh", "window:w"),
        ],
    );
    assert!(matches!(
        host.agent_pane(STUB_TAB, &agent),
        Err(RootPaneError::WorkspaceGone(_))
    ));
    fs::remove_dir_all(root).expect("cleanup");
    fs::remove_dir_all(path).expect("cleanup");
}

#[cfg(unix)]
#[test]
fn a_closed_rex_tab_reopens_in_its_session_and_a_closed_session_in_the_one_tsk_runs_in() {
    let (path, profiles) = profiles();
    let (mut state, id, mut host, root, _) = rex_dispatched("tab-gone", &profiles);
    let task = state.get(id).expect("task").clone();

    // The tab was closed; its session is open: gone, and a relaunch opens a new tab there.
    rex_layout(
        &root,
        &["window:mine"],
        &[("block:dev", "dev", "window:mine")],
    );
    rex_block_runs(&root, "block:dev", "node");
    let (route, _) = start_route_checked(&task, "you", HostKind::Rex, &mut host);
    assert!(matches!(route, StartRoute::AgentGone { .. }), "{route:?}");
    let mut elsewhere = host.clone().in_rex_session(Some("session:here".into()));
    fs::write(root.join("rex.log"), "").expect("log");
    let result = run_with_host(
        &mut state,
        id,
        &profiles,
        true,
        HostKind::Rex,
        &mut elsewhere,
    )
    .expect("relaunch");
    assert_eq!(
        result.record.session, STUB_TAB,
        "back in the recorded session"
    );
    let log = rex_log(&root);
    let window = log
        .lines()
        .find(|line| line.contains("session.new_window"))
        .expect("a new tab");
    assert!(
        window.contains("\"session_id\":\"session:stub\""),
        "{window}"
    );
    assert!(
        !log.contains("block:dev") && !log.contains("session kill"),
        "{log}"
    );

    // The whole session is gone: the new tab opens in the session tsk runs in.
    fs::write(root.join("gone"), "").expect("gone");
    let task = state.get(id).expect("task").clone();
    let (route, _) = start_route_checked(&task, "you", HostKind::Rex, &mut elsewhere);
    assert!(matches!(route, StartRoute::AgentGone { .. }), "{route:?}");
    fs::write(root.join("rex.log"), "").expect("log");
    let result = run_with_host(
        &mut state,
        id,
        &profiles,
        true,
        HostKind::Rex,
        &mut elsewhere,
    )
    .expect("relaunch");
    assert_eq!(result.record.session, "session:here/window:w");
    let window = rex_log(&root)
        .lines()
        .find(|line| line.contains("session.new_window"))
        .map(str::to_string)
        .expect("a new tab");
    assert!(
        window.contains("\"session_id\":\"session:here\""),
        "{window}"
    );

    // Outside Rex there is no session to open it in: refused, nothing opens.
    let mut nowhere = host.clone().in_rex_session(None);
    fs::write(root.join("rex.log"), "").expect("log");
    let error = run_with_host(&mut state, id, &profiles, true, HostKind::Rex, &mut nowhere)
        .expect_err("refused");
    assert!(error.to_string().contains("no Rex session"), "{error}");
    assert!(!rex_log(&root).contains("new_window"), "{}", rex_log(&root));
    fs::remove_dir_all(root).expect("cleanup");
    fs::remove_dir_all(path).expect("cleanup");
}

#[cfg(unix)]
#[test]
fn a_moved_rex_tab_is_followed_for_liveness_reply_relaunch_and_cleanup() {
    let (path, profiles) = profiles();
    let (mut state, id, mut host, root, project) = rex_dispatched("moved", &profiles);
    let number = state.get(id).and_then(|task| task.number).expect("number");
    let task = state.get(id).expect("task").clone();
    rex_move_tab(&root);

    // Liveness and a reply reach the agent in the session the tab moved to.
    rex_reports(&root, &["working"], "2.1.318", None);
    let (route, check) = start_route_checked(&task, "you", HostKind::Rex, &mut host);
    assert_eq!(route, StartRoute::Plain);
    assert!(
        matches!(&check, AgentCheck::Running { pane, name: Some(_), .. } if pane == "session:there/block:b"),
        "{check:?}"
    );
    fs::write(root.join("rex.log"), "").expect("log");
    let delivery = deliver_reply(&task, &check, "unblocked", Some("yes"), &mut host);
    assert_eq!(delivery, Some(Delivery::Sent));
    let log = rex_log(&root);
    assert!(
        log.contains("send-key -s session:there -b block:b enter"),
        "{log}"
    );

    // The agent still runs there: a relaunch refuses and opens nothing.
    rex_reports(&root, &[], "login", None);
    fs::write(root.join("rex.log"), "").expect("log");
    let error = run_with_host(&mut state, id, &profiles, true, HostKind::Rex, &mut host)
        .expect_err("refused");
    assert!(
        error.to_string().contains(&format!(
            "t{number}-implementer still runs in rex tab {STUB_TAB}"
        )),
        "{error}"
    );
    let log = rex_log(&root);
    assert!(
        !log.contains("new_window") && !log.contains("new_split"),
        "{log}"
    );
    assert_eq!(
        state.get(id).unwrap().dispatch.as_ref().unwrap().session,
        STUB_TAB,
        "the record keeps the session the tab opened in"
    );

    // Cleanup closes the tab where it is now, then removes the worktree.
    let worktree = PathBuf::from(&state.get(id).unwrap().dispatch.clone().unwrap().worktree);
    fs::write(root.join("rex.log"), "").expect("log");
    clean_with_host(&mut state, id, HostKind::Rex, &mut host).expect("clean");
    let log = rex_log(&root);
    assert!(
        log.contains(
            "session.close_window {\"session_id\":\"session:there\",\"window_id\":\"window:w\"}"
        ),
        "{log}"
    );
    assert!(!worktree.exists());
    assert!(project.exists());
    fs::remove_dir_all(root).expect("cleanup");
    fs::remove_dir_all(path).expect("cleanup");
}

#[cfg(unix)]
#[test]
fn a_rex_tab_that_moves_while_it_closes_is_looked_up_again_before_cleanup_goes_on() {
    let (path, profiles) = profiles();
    let (mut state, id, mut host, root, _) = rex_dispatched("close-moves", &profiles);
    let worktree = PathBuf::from(&state.get(id).unwrap().dispatch.clone().unwrap().worktree);
    // The tab is in its session when looked up, and moves before the close lands.
    fs::write(root.join("close-moves"), "").expect("moves");
    fs::write(
        root.join("resolve.json"),
        serde_json::json!({"results": [{"query": "window:w", "status": "resolved", "target": {
            "kind": "window", "session_id": "session:there", "window_id": "window:w",
        }}]})
        .to_string(),
    )
    .expect("resolve");
    fs::write(root.join("rex.log"), "").expect("log");
    clean_with_host(&mut state, id, HostKind::Rex, &mut host).expect("clean");
    let closes = rex_log(&root)
        .lines()
        .filter(|line| line.contains("session.close_window"))
        .map(str::to_string)
        .collect::<Vec<_>>();
    assert_eq!(closes.len(), 2, "{closes:?}");
    assert!(closes[0].contains("session:stub"), "{closes:?}");
    assert!(closes[1].contains("session:there"), "{closes:?}");
    assert!(!worktree.exists());

    // A tab Rex cannot find after a close that found nothing is closed.
    let (mut state, id, mut host, root2, _) = rex_dispatched("close-gone", &profiles);
    fs::write(root2.join("close-moves"), "").expect("moves");
    clean_with_host(&mut state, id, HostKind::Rex, &mut host).expect("clean");
    fs::remove_dir_all(root).expect("cleanup");
    fs::remove_dir_all(root2).expect("cleanup");
    fs::remove_dir_all(path).expect("cleanup");
}

#[cfg(unix)]
#[test]
fn an_unreadable_rex_lookup_never_reads_a_moved_tab_as_gone() {
    let (path, profiles) = profiles();
    for (case, answer) in [
        ("empty", "{}".to_string()),
        (
            "ambiguous",
            r#"{"results":[{"query":"window:w","status":"ambiguous"}]}"#.to_string(),
        ),
        (
            "unknown",
            r#"{"results":[{"query":"window:w","status":"maybe"}]}"#.to_string(),
        ),
        (
            "other-window",
            r#"{"results":[{"query":"window:w","status":"resolved","target":{"kind":"window","session_id":"session:there","window_id":"window:x"}}]}"#
                .to_string(),
        ),
        ("not-json", "not json".to_string()),
        (
            "other-query",
            r#"{"results":[{"query":"window:x","status":"not_found"}]}"#.to_string(),
        ),
        (
            "no-query",
            r#"{"results":[{"status":"not_found"}]}"#.to_string(),
        ),
        (
            "bare-session",
            r#"{"results":[{"query":"window:w","status":"resolved","target":{"kind":"window","session_id":"session:","window_id":"window:w"}}]}"#
                .to_string(),
        ),
    ] {
        let (mut state, id, mut host, root, _) = rex_dispatched(case, &profiles);
        let worktree =
            PathBuf::from(&state.get(id).unwrap().dispatch.clone().unwrap().worktree);
        rex_move_tab(&root);
        fs::write(root.join("resolve.json"), answer).expect("resolve");
        // The agent exited, so a tab read as gone would relaunch it.
        rex_reports(&root, &[], "", None);
        let task = state.get(id).expect("task").clone();
        let (route, check) = start_route_checked(&task, "you", HostKind::Rex, &mut host);
        assert_eq!(route, StartRoute::Plain, "{case}");
        assert!(matches!(check, AgentCheck::Unreachable { .. }), "{case}: {check:?}");
        fs::write(root.join("rex.log"), "").expect("log");
        assert!(
            run_with_host(&mut state, id, &profiles, true, HostKind::Rex, &mut host).is_err(),
            "{case}"
        );
        assert!(!rex_log(&root).contains("new_window"), "{case}");
        let error = clean_with_host(&mut state, id, HostKind::Rex, &mut host)
            .expect_err("refused");
        assert!(matches!(error, CleanupError::Host(_)), "{case}: {error:?}");
        assert!(worktree.exists(), "{case}: the worktree stays");
        assert!(!rex_log(&root).contains("close_window"), "{case}");
        fs::remove_dir_all(root).expect("cleanup");
    }
    fs::remove_dir_all(path).expect("cleanup");
}

#[cfg(unix)]
#[test]
fn a_rex_without_target_resolve_finds_a_moved_tab_session_by_session() {
    let (path, profiles) = profiles();
    let (state, id, mut host, root, _) = rex_dispatched("listing", &profiles);
    let task = state.get(id).expect("task").clone();
    rex_move_tab(&root);
    fs::remove_file(root.join("resolve.json")).expect("rm");
    fs::write(root.join("resolve-missing"), "").expect("old rex");
    fs::write(
        root.join("sessions.json"),
        r#"{"sessions":[{"session_id":"session:stub"},{"session_id":"session:there"}]}"#,
    )
    .expect("sessions");
    rex_reports(&root, &["idle"], "2.1.318", None);
    let (_, check) = start_route_checked(&task, "you", HostKind::Rex, &mut host);
    assert!(
        matches!(&check, AgentCheck::Running { pane, .. } if pane == "session:there/block:b"),
        "{check:?}"
    );

    // A session list Rex cannot read is never an empty server.
    fs::write(root.join("sessions.json"), "{}").expect("sessions");
    let (route, check) = start_route_checked(&task, "you", HostKind::Rex, &mut host);
    assert_eq!(route, StartRoute::Plain);
    assert!(matches!(check, AgentCheck::Unreachable { .. }), "{check:?}");

    // Nothing holds the tab in any listed session: gone.
    fs::write(
        root.join("sessions.json"),
        r#"{"sessions":[{"session_id":"session:stub"}]}"#,
    )
    .expect("sessions");
    let (route, _) = start_route_checked(&task, "you", HostKind::Rex, &mut host);
    assert!(matches!(route, StartRoute::AgentGone { .. }), "{route:?}");
    fs::remove_dir_all(root).expect("cleanup");
    fs::remove_dir_all(path).expect("cleanup");
}

#[cfg(unix)]
#[test]
fn a_rex_launch_taken_back_closes_its_tab_where_it_moved() {
    let (_, project) = rex_repo("rollback-moved");
    let root = project.parent().expect("root").to_path_buf();
    let stub = rex_stub(&root, "t1-implementer");
    let mut host = SystemDispatchHost::in_state_dir(root.join("state"))
        .on(HostKind::Rex)
        .with_rex(&stub)
        .in_rex_session(Some("session:stub".into()));
    let created = host
        .create_worktree(&project, "tsk/t1-moved", Some("main"), "t1-implementer")
        .expect("worktree");
    let (tab, _) = host
        .open_agent_session(None, "t1-implementer", &created.path, &["true".into()])
        .map_err(|error| format!("{error:?}"))
        .expect("tab");
    assert_eq!(tab.as_str(), STUB_TAB);
    rex_move_tab(&root);
    fs::write(root.join("rex.log"), "").expect("log");
    host.remove_host_worktree(&tab).expect("taken back");
    let log = rex_log(&root);
    assert!(
        log.contains(
            "session.close_window {\"session_id\":\"session:there\",\"window_id\":\"window:w\"}"
        ),
        "{log}"
    );
    assert!(!created.path.exists());
    fs::remove_dir_all(root).expect("cleanup");
}

#[cfg(unix)]
#[test]
fn a_rex_terminal_with_only_rex_block_dispatches_into_the_session_holding_that_block() {
    let (path, profiles) = profiles();
    let resolved = |root: &Path| {
        fs::write(
            root.join("resolve.json"),
            serde_json::json!({"results": [{"query": "block:me", "status": "resolved", "target": {
                "kind": "block", "session_id": "session:mine", "window_id": "window:mine",
                "block_id": "block:me",
            }}]})
            .to_string(),
        )
        .expect("resolve");
    };
    let here = |session: Option<&str>| rex::RexHere {
        block: Some("block:me".into()),
        session: session.map(str::to_string),
    };
    let (state, id, _, root, _) = rex_dispatched_from("rex-block", &profiles, here(None), resolved)
        .map_err(|(error, _)| error.to_string())
        .expect("dispatch");
    let record = state.get(id).unwrap().dispatch.clone().unwrap();
    assert_eq!(record.session, "session:mine/window:w");
    let log = rex_log(&root);
    let window = log
        .lines()
        .find(|line| line.contains("session.new_window"))
        .expect("a new tab");
    assert!(
        window.contains("\"session_id\":\"session:mine\""),
        "{window}"
    );
    assert!(log.contains("target.resolve"), "{log}");
    fs::remove_dir_all(root).expect("cleanup");

    // REX_BLOCK wins over a stale REX_SESSION.
    let (state, id, _, root, _) = rex_dispatched_from(
        "rex-block-stale",
        &profiles,
        here(Some("session:stale")),
        resolved,
    )
    .map_err(|(error, _)| error.to_string())
    .expect("dispatch");
    assert_eq!(
        state.get(id).unwrap().dispatch.as_ref().unwrap().session,
        "session:mine/window:w"
    );
    fs::remove_dir_all(root).expect("cleanup");

    // A block Rex no longer has refuses, even with REX_SESSION set, and leaves no worktree.
    let Err((error, root)) = rex_dispatched_from(
        "rex-block-dead",
        &profiles,
        here(Some("session:stale")),
        |_| {},
    ) else {
        panic!("a dead REX_BLOCK dispatched");
    };
    assert!(error.to_string().contains("no longer open"), "{error}");
    let log = rex_log(&root);
    assert!(!log.contains("new_window"), "{log}");
    let worktrees = Command::new("git")
        .arg("-C")
        .arg(root.join("repo"))
        .args(["worktree", "list", "--porcelain"])
        .output()
        .expect("git");
    assert_eq!(
        String::from_utf8_lossy(&worktrees.stdout)
            .matches("worktree ")
            .count(),
        1,
        "only the project's own checkout"
    );
    fs::remove_dir_all(root).expect("cleanup");
    fs::remove_dir_all(path).expect("cleanup");
}

#[cfg(unix)]
#[test]
fn a_rex_window_list_that_names_no_tab_is_never_a_gone_tab() {
    let (path, profiles) = profiles();
    let (mut state, id, mut host, root, _) = rex_dispatched("windows-unreadable", &profiles);
    // The agent exited, so a readable answer would relaunch it.
    rex_reports(&root, &[], "", None);
    for answer in [
        r#"{}"#,
        r#"{"windows":{}}"#,
        r#"{"windows":[{"label":"t1"}]}"#,
    ] {
        fs::write(root.join("windows.json"), answer).expect("windows");
        let task = state.get(id).expect("task").clone();
        let (route, check) = start_route_checked(&task, "you", HostKind::Rex, &mut host);
        assert_eq!(route, StartRoute::Plain, "{answer}");
        assert!(
            matches!(check, AgentCheck::Unreachable { .. }),
            "{answer}: {check:?}"
        );
        fs::write(root.join("rex.log"), "").expect("log");
        let error = run_with_host(&mut state, id, &profiles, true, HostKind::Rex, &mut host)
            .expect_err("refused");
        assert!(error.to_string().contains("no readable windows"), "{error}");
        let log = rex_log(&root);
        assert!(
            !log.contains("new_window") && !log.contains("new_split"),
            "{answer}: {log}"
        );
        // Cleanup cannot tell whether the tab is open either.
        assert!(rex::workspace_exists(&root.join("rex"), STUB_TAB).is_err());
    }
    fs::remove_dir_all(root).expect("cleanup");
    fs::remove_dir_all(path).expect("cleanup");
}

#[cfg(unix)]
#[test]
fn a_rex_block_list_that_names_no_block_is_never_an_empty_session() {
    let (path, profiles) = profiles();
    let (mut state, id, mut host, root, _) = rex_dispatched("blocks-unreadable", &profiles);
    let number = state.get(id).and_then(|task| task.number).expect("number");
    let readable = fs::read_to_string(root.join("blocks.json")).expect("blocks");
    // A reply checked while the list was readable.
    rex_reports(&root, &["idle"], "2.1.318", None);
    let task = state.get(id).expect("task").clone();
    let (_, running) = start_route_checked(&task, "you", HostKind::Rex, &mut host);
    assert!(matches!(running, AgentCheck::Running { .. }), "{running:?}");
    // The agent exited, so a readable empty or bare tab would relaunch it.
    rex_reports(&root, &[], "", None);
    let legacy = |state: &mut DomainState| {
        let mut record = state
            .get(id)
            .and_then(|task| task.dispatch.clone())
            .expect("record");
        record.session = "session:stub".into();
        state.record_dispatch(id, record).expect("legacy record");
    };
    let mut legacy_state = state.clone();
    legacy(&mut legacy_state);
    let worktree = PathBuf::from(&state.get(id).unwrap().dispatch.clone().unwrap().worktree);
    for answer in [
        r#"{}"#.to_string(),
        r#"{"blocks":{}}"#.to_string(),
        format!(r#"{{"blocks":[{{"label":"t{number}-implementer","window_id":"window:w"}}]}}"#),
    ] {
        fs::write(root.join("blocks.json"), &answer).expect("blocks");
        for state in [&mut state, &mut legacy_state] {
            let task = state.get(id).expect("task").clone();
            let (route, check) = start_route_checked(&task, "you", HostKind::Rex, &mut host);
            assert_eq!(route, StartRoute::Plain, "{answer}");
            assert!(
                matches!(check, AgentCheck::Unreachable { .. }),
                "{answer}: {check:?}"
            );
            fs::write(root.join("rex.log"), "").expect("log");
            let error = run_with_host(state, id, &profiles, true, HostKind::Rex, &mut host)
                .expect_err("refused");
            assert!(error.to_string().contains("no readable blocks"), "{error}");
            let log = rex_log(&root);
            assert!(
                !log.contains("new_window")
                    && !log.contains("new_split")
                    && !log.contains("session.create"),
                "{answer}: {log}"
            );
            // A reply is not typed into a session whose blocks cannot be read.
            let delivery = deliver_reply(&task, &running, "unblocked", Some("yes"), &mut host);
            assert!(
                matches!(&delivery, Some(Delivery::Unreachable(_))),
                "{answer}: {delivery:?}"
            );
            assert!(!rex_log(&root).contains("block.event"), "{answer}");
        }
        // Cleanup of a dispatch from before tabs cannot tell what the session holds: it
        // refuses before the worktree, and the session stays.
        fs::write(root.join("rex.log"), "").expect("log");
        let error =
            clean_with_host(&mut legacy_state, id, HostKind::Rex, &mut host).expect_err("refused");
        assert!(error.to_string().contains("no readable blocks"), "{error}");
        assert!(!rex_log(&root).contains("session kill"), "{answer}");
        assert!(worktree.exists(), "{answer}: the worktree stays");
        assert!(rex::workspace_exists(&root.join("rex"), "session:stub").is_err());
    }
    // An empty list stays a readable, empty session.
    fs::write(root.join("blocks.json"), r#"{"blocks":[]}"#).expect("blocks");
    let task = legacy_state.get(id).expect("task").clone();
    let (route, _) = start_route_checked(&task, "you", HostKind::Rex, &mut host);
    assert!(matches!(route, StartRoute::AgentGone { .. }), "{route:?}");
    fs::write(root.join("blocks.json"), readable).expect("blocks");
    fs::remove_dir_all(root).expect("cleanup");
    fs::remove_dir_all(path).expect("cleanup");
}

#[cfg(unix)]
#[test]
fn a_rex_process_reply_that_names_no_program_or_exit_is_never_an_exited_agent() {
    let (path, profiles) = profiles();
    let (mut state, id, mut host, root, _) = rex_dispatched("process-unreadable", &profiles);
    for answer in ["{}", "null"] {
        fs::write(root.join("process.json"), answer).expect("process");
        let task = state.get(id).expect("task").clone();
        let (route, check) = start_route_checked(&task, "you", HostKind::Rex, &mut host);
        assert_eq!(route, StartRoute::Plain, "{answer}");
        assert!(
            matches!(check, AgentCheck::Unreachable { .. }),
            "{answer}: {check:?}"
        );
        fs::write(root.join("rex.log"), "").expect("log");
        let error = run_with_host(&mut state, id, &profiles, true, HostKind::Rex, &mut host)
            .expect_err("refused");
        assert!(
            error.to_string().contains("no readable program or exit"),
            "{answer}: {error}"
        );
        let log = rex_log(&root);
        assert!(
            !log.contains("new_split")
                && !log.contains("new_window")
                && !log.contains("block.close")
                && !log.contains("set_block_label"),
            "{answer}: {log}"
        );
    }
    // Rex's answer for a block whose program was killed: no program, its last exit.
    fs::write(
        root.join("process.json"),
        r#"{"last_exit":{"exit_code":-1,"error":"signal: terminated"},"home":"/home/u"}"#,
    )
    .expect("process");
    let task = state.get(id).expect("task").clone();
    let (route, _) = start_route_checked(&task, "you", HostKind::Rex, &mut host);
    assert!(matches!(route, StartRoute::AgentGone { .. }), "{route:?}");
    fs::write(root.join("rex.log"), "").expect("log");
    let result =
        run_with_host(&mut state, id, &profiles, true, HostKind::Rex, &mut host).expect("relaunch");
    assert_eq!(result.record.session, STUB_TAB);
    let log = rex_log(&root);
    assert!(log.contains("session.new_split"), "{log}");
    assert!(
        log.contains("block.close {\"block_id\":\"block:b\",\"session_id\":\"session:stub\"}"),
        "{log}"
    );
    fs::remove_dir_all(root).expect("cleanup");
    fs::remove_dir_all(path).expect("cleanup");
}

#[cfg(unix)]
#[test]
fn a_rex_block_that_names_no_tab_is_never_dropped_from_a_recorded_tab() {
    let (path, profiles) = profiles();
    let (mut state, id, mut host, root, _) = rex_dispatched("block-no-tab", &profiles);
    let number = state.get(id).and_then(|task| task.number).expect("number");
    // The agent exited, so a tab read as empty or bare would get a new agent.
    rex_reports(&root, &[], "", None);
    for answer in [
        serde_json::json!({"blocks": [
            {"block_id": "block:b", "label": format!("t{number}-implementer")},
        ]}),
        serde_json::json!({"blocks": [
            {"block_id": "block:b", "label": format!("t{number}-implementer"), "window_id": null},
        ]}),
        serde_json::json!({"blocks": [
            {"block_id": "block:x", "label": "dev server", "window_id": "window:w"},
            {"block_id": "block:b", "label": format!("t{number}-implementer"), "window_id": 7},
        ]}),
    ] {
        fs::write(root.join("blocks.json"), answer.to_string()).expect("blocks");
        fs::write(root.join("rex.log"), "").expect("log");
        let error = run_with_host(&mut state, id, &profiles, true, HostKind::Rex, &mut host)
            .expect_err("refused");
        assert!(
            error.to_string().contains("no readable tab"),
            "{answer}: {error}"
        );
        let log = rex_log(&root);
        assert!(
            !log.contains("new_split")
                && !log.contains("new_window")
                && !log.contains("block.close"),
            "{answer}: {log}"
        );
    }
    fs::remove_dir_all(root).expect("cleanup");
    fs::remove_dir_all(path).expect("cleanup");
}

/// A second assigned task in the project of `id`, numbered, ready to dispatch.
#[cfg(unix)]
fn another_rex_task(state: &mut DomainState, project: &Path) -> Uuid {
    let id = state
        .create_assigned(
            "Second",
            None,
            TaskScope::Project {
                path: project.to_string_lossy().into_owned(),
            },
            ProvenanceOrigin::Manual,
            None,
            Some("implementer".into()),
        )
        .expect("task");
    state.assign_numbers_for_persistence();
    id
}

#[cfg(unix)]
#[test]
fn a_new_tab_rex_names_without_a_block_closes_and_records_nothing() {
    let (path, profiles) = profiles();
    let (mut state, _, mut host, root, project) = rex_dispatched("no-block", &profiles);
    let id = another_rex_task(&mut state, &project);
    fs::write(root.join("window-no-block"), "").expect("marker");
    fs::write(root.join("rex.log"), "").expect("log");
    let error = run_with_host_base(
        &mut state,
        id,
        &profiles,
        false,
        HostKind::Rex,
        Some("main"),
        &mut host,
    )
    .expect_err("no agent block");
    assert!(error.to_string().contains("returned no block"), "{error}");
    let log = rex_log(&root);
    assert!(log.contains(STUB_TAB_CLOSE), "the tab closes again: {log}");
    assert!(!log.contains("session kill"), "{log}");
    assert!(!log.contains("set_block_label"), "{log}");
    assert_eq!(state.get(id).unwrap().dispatch, None, "nothing recorded");
    fs::remove_dir_all(root).expect("cleanup");
    fs::remove_dir_all(path).expect("cleanup");
}

#[cfg(unix)]
#[test]
fn a_rex_tab_moving_during_a_relaunch_check_never_gets_a_second_agent() {
    let (path, profiles) = profiles();
    let (mut state, id, mut host, root, _) = rex_dispatched("relaunch-moves", &profiles);
    let number = state.get(id).and_then(|task| task.number).expect("number");
    // The agent block is found in its session; the tab moves before its program is read.
    fs::write(
        root.join("resolve.json"),
        serde_json::json!({"results": [{"query": "window:w", "status": "resolved", "target": {
            "kind": "window", "session_id": "session:there", "window_id": "window:w",
        }}]})
        .to_string(),
    )
    .expect("resolve");
    rex_reports(&root, &[], "login", None);
    fs::write(root.join("process-moves"), "").expect("moves");
    fs::write(root.join("rex.log"), "").expect("log");
    let error = run_with_host(&mut state, id, &profiles, true, HostKind::Rex, &mut host)
        .expect_err("refused");
    assert!(
        error
            .to_string()
            .contains(&format!("t{number}-implementer still runs in rex tab")),
        "{error}"
    );
    let log = rex_log(&root);
    assert!(
        log.contains("block call -s session:there -b block:b process"),
        "read again where it moved: {log}"
    );
    assert!(
        !log.contains("new_window") && !log.contains("new_split") && !log.contains("write"),
        "{log}"
    );
    fs::remove_dir_all(root).expect("cleanup");
    fs::remove_dir_all(path).expect("cleanup");
}

#[cfg(unix)]
#[test]
fn a_new_rex_tab_never_opens_beside_the_recorded_tab_while_it_holds_a_block() {
    let (path, profiles) = profiles();
    let (_, _, _, root, _) = rex_dispatched("tab-session-open", &profiles);
    let rex = root.join("rex");
    let here = rex::RexHere {
        block: None,
        session: Some("session:here".into()),
    };
    // Open in its own session, with the agent's block: refused.
    let error = rex::tab_session(&rex, Some(STUB_TAB), &here).expect_err("refused");
    assert!(error.contains("still open in session:stub"), "{error}");
    // Moved to another session: refused there too.
    rex_move_tab(&root);
    let error = rex::tab_session(&rex, Some(STUB_TAB), &here).expect_err("refused");
    assert!(error.contains("still open in session:there"), "{error}");
    // Closed, its session open: the new tab opens in the recorded session.
    fs::remove_file(root.join("away")).expect("rm");
    fs::remove_file(root.join("resolve.json")).expect("rm");
    rex_layout(
        &root,
        &["window:mine"],
        &[("block:dev", "dev", "window:mine")],
    );
    assert_eq!(
        rex::tab_session(&rex, Some(STUB_TAB), &here).as_deref(),
        Ok("session:stub")
    );
    fs::remove_dir_all(root).expect("cleanup");
    fs::remove_dir_all(path).expect("cleanup");
}

#[cfg(unix)]
#[test]
fn a_new_rex_tab_without_a_block_that_will_not_close_keeps_its_worktree() {
    let (path, profiles) = profiles();
    let (mut state, _, mut host, root, project) = rex_dispatched("no-block-stuck", &profiles);
    let id = another_rex_task(&mut state, &project);
    fs::write(root.join("window-no-block"), "").expect("marker");
    fs::write(root.join("kill-fails"), "").expect("close fails");
    let error = run_with_host_base(
        &mut state,
        id,
        &profiles,
        false,
        HostKind::Rex,
        Some("main"),
        &mut host,
    )
    .expect_err("no agent block");
    assert!(error.to_string().contains("could not be closed"), "{error}");
    assert_eq!(state.get(id).unwrap().dispatch, None, "nothing recorded");
    let worktrees = Command::new("git")
        .arg("-C")
        .arg(&project)
        .args(["worktree", "list", "--porcelain"])
        .output()
        .expect("git");
    assert_eq!(
        String::from_utf8_lossy(&worktrees.stdout)
            .matches("worktree ")
            .count(),
        3,
        "the project, the first task and this one stay"
    );
    fs::remove_dir_all(root).expect("cleanup");
    fs::remove_dir_all(path).expect("cleanup");
}

#[cfg(unix)]
#[test]
fn a_new_tab_rex_does_not_name_is_never_invented_or_closed() {
    let (path, profiles) = profiles();
    let (mut state, _, mut host, root, project) = rex_dispatched("no-tab", &profiles);
    let id = another_rex_task(&mut state, &project);
    fs::write(root.join("window-unreadable"), "").expect("marker");
    fs::write(root.join("rex.log"), "").expect("log");
    let error = run_with_host_base(
        &mut state,
        id,
        &profiles,
        false,
        HostKind::Rex,
        Some("main"),
        &mut host,
    )
    .expect_err("no readable tab");
    assert!(error.to_string().contains("may have opened"), "{error}");
    let log = rex_log(&root);
    assert!(!log.contains("close_window"), "no tab id to close: {log}");
    assert!(!log.contains("session kill"), "{log}");
    assert!(!log.contains("set_block_label"), "{log}");
    assert_eq!(state.get(id).unwrap().dispatch, None, "nothing recorded");
    // The tab may run the agent in the new worktree: its checkout and branch stay.
    let worktrees = Command::new("git")
        .arg("-C")
        .arg(&project)
        .args(["worktree", "list", "--porcelain"])
        .output()
        .expect("git");
    let worktrees = String::from_utf8_lossy(&worktrees.stdout).into_owned();
    let kept = worktrees
        .split("\n\n")
        .filter(|entry| !entry.trim().is_empty())
        .collect::<Vec<_>>();
    assert_eq!(
        kept.len(),
        3,
        "the project, the first task and this one: {worktrees}"
    );
    let entry = kept[2];
    let checkout = entry
        .lines()
        .find_map(|line| line.strip_prefix("worktree "))
        .expect("worktree path");
    let branch = entry
        .lines()
        .find_map(|line| line.strip_prefix("branch refs/heads/"))
        .expect("worktree branch");
    assert!(
        Path::new(checkout).is_dir(),
        "the worktree stays: {checkout}"
    );
    let message = error.to_string();
    let name = Path::new(checkout)
        .file_name()
        .expect("name")
        .to_string_lossy();
    assert!(
        message.contains(&format!("{name} and branch {branch} kept")),
        "{message}"
    );
    fs::remove_dir_all(root).expect("cleanup");
    fs::remove_dir_all(path).expect("cleanup");
}

#[cfg(unix)]
#[test]
fn a_rex_dispatch_from_before_tabs_keeps_its_whole_session() {
    let (path, profiles) = profiles();
    let (mut state, id, mut host, root, _) = rex_dispatched("legacy", &profiles);
    let number = state.get(id).and_then(|task| task.number).expect("number");
    let agent = format!("t{number}-implementer");
    // A record from before tabs: the bare session id it opened.
    let mut record = state
        .get(id)
        .and_then(|task| task.dispatch.clone())
        .expect("record");
    record.session = "session:stub".into();
    state.record_dispatch(id, record).expect("legacy record");
    let task = state.get(id).expect("task").clone();

    // Liveness reads the whole session: its agent block in any window.
    rex_layout(
        &root,
        &["window:a", "window:b"],
        &[
            ("block:x", "zsh", "window:a"),
            ("block:b", &agent, "window:b"),
        ],
    );
    assert_eq!(
        host.agent_pane("session:stub", &agent),
        Ok("session:stub/block:b".into())
    );
    // Its agent block closed and something runs in another window: uncertain.
    rex_layout(
        &root,
        &["window:a", "window:b"],
        &[
            ("block:x", "zsh", "window:a"),
            ("block:y", "dev", "window:b"),
        ],
    );
    rex_block_runs(&root, "block:x", "-zsh");
    rex_block_runs(&root, "block:y", "node");
    let (route, _) = start_route_checked(&task, "you", HostKind::Rex, &mut host);
    assert_eq!(route, StartRoute::Plain);

    // The session now also holds a newer dispatch's tab: which tab was this agent's cannot
    // be told, so cleanup closes nothing and says so.
    rex_layout(
        &root,
        &["window:a", "window:w2"],
        &[
            ("block:b", &agent, "window:a"),
            ("block:n", "t77-implementer", "window:w2"),
        ],
    );
    fs::write(root.join("rex.log"), "").expect("log");
    let error = clean_with_host(&mut state, id, HostKind::Rex, &mut host).expect_err("refused");
    assert!(
        error.to_string().contains("other work beside it"),
        "{error}"
    );
    assert!(
        error
            .to_string()
            .ends_with("close the session yourself if its work is done"),
        "{error}"
    );
    let log = rex_log(&root);
    assert!(!log.contains("session kill"), "{log}");
    assert!(!log.contains("close_window"), "{log}");

    // Its own tab is gone and the one tab left is another task's: never this session's
    // to close.
    rex_layout(
        &root,
        &["window:w2"],
        &[("block:n", "t77-implementer", "window:w2")],
    );
    fs::write(root.join("rex.log"), "").expect("log");
    let error = clean_with_host(&mut state, id, HostKind::Rex, &mut host).expect_err("refused");
    assert!(
        error
            .to_string()
            .contains(&format!("no block of T{number}'s agent")),
        "{error}"
    );
    let log = rex_log(&root);
    assert!(!log.contains("session kill"), "{log}");
    assert!(!log.contains("close_window"), "{log}");

    // One tab holding its agent beside another task's block: refused too.
    rex_layout(
        &root,
        &["window:a"],
        &[
            ("block:b", &agent, "window:a"),
            ("block:n", "t77-implementer", "window:a"),
        ],
    );
    fs::write(root.join("rex.log"), "").expect("log");
    clean_with_host(&mut state, id, HostKind::Rex, &mut host).expect_err("refused");
    assert!(
        !rex_log(&root).contains("session kill"),
        "{}",
        rex_log(&root)
    );

    // Holding only its own tab, the session it opened closes, as it did then.
    rex_layout(&root, &["window:a"], &[("block:b", &agent, "window:a")]);
    fs::write(root.join("rex.log"), "").expect("log");
    clean_with_host(&mut state, id, HostKind::Rex, &mut host).expect("clean");
    let log = rex_log(&root);
    assert!(log.contains("session kill session:stub"), "{log}");
    assert!(!log.contains("close_window"), "{log}");

    // A relaunch after its session closed opens a tab in the session tsk runs in, and the
    // record becomes a tab's.
    fs::write(root.join("gone"), "").expect("gone");
    let mut here = host.clone().in_rex_session(Some("session:here".into()));
    fs::write(root.join("rex.log"), "").expect("log");
    let result =
        run_with_host(&mut state, id, &profiles, true, HostKind::Rex, &mut here).expect("relaunch");
    assert_eq!(result.record.session, "session:here/window:w");
    fs::remove_dir_all(root).expect("cleanup");
    fs::remove_dir_all(path).expect("cleanup");
}

#[cfg(unix)]
#[test]
fn a_renamed_agent_block_or_another_tasks_block_is_never_this_tasks_agent() {
    let (path, profiles) = profiles();
    let (mut state, id, mut host, root, _) = rex_dispatched("renamed", &profiles);
    let number = state.get(id).and_then(|task| task.number).expect("number");
    let task = state.get(id).expect("task").clone();
    let ours = format!("t{number}-implementer");
    let blocks = |entries: &[(&str, &str)]| {
        let blocks = entries
            .iter()
            .map(|(id, label)| serde_json::json!({"block_id": id, "label": label, "window_id": "window:w"}))
            .collect::<Vec<_>>();
        fs::write(
            root.join("blocks.json"),
            serde_json::json!({ "blocks": blocks }).to_string(),
        )
        .expect("blocks");
    };
    // Something runs in the block that is not labelled as this task's agent: it may be the
    // agent renamed.
    rex_reports(&root, &[], "node", None);

    for case in [
        vec![("block:b", "renamed by hand")],
        vec![("block:x", "t99-other")],
    ] {
        blocks(&case);
        fs::write(root.join("rex.log"), "").expect("log");
        // The session is open: uncertain, so the start is plain and asks for no relaunch.
        let (route, check) = start_route_checked(&task, "you", HostKind::Rex, &mut host);
        assert_eq!(route, StartRoute::Plain, "{case:?}");
        assert!(
            matches!(check, AgentCheck::Unreachable { .. }),
            "{case:?}: {check:?}"
        );
        // A relaunch launches nothing beside it.
        let error = run_with_host(&mut state, id, &profiles, true, HostKind::Rex, &mut host)
            .expect_err("no second agent session");
        assert!(error.to_string().contains("no block labelled"), "{error}");
        assert!(error.to_string().contains("runs node"), "{error}");
        let log = rex_log(&root);
        assert!(!log.contains("session.create"), "{case:?}: {log}");
        assert!(!log.contains("session kill"), "{case:?}: {log}");
        assert!(!log.contains("new_split"), "{case:?}: {log}");
    }

    // Beside another task's block, this task's own is found.
    blocks(&[("block:x", "t99-other"), ("block:b", &ours)]);
    assert_eq!(
        host.agent_pane(STUB_TAB, &ours),
        Ok("session:stub/block:b".into())
    );
    // A block this task's earlier assignee labelled is still this task's.
    blocks(&[
        ("block:x", "t99-other"),
        ("block:b", &format!("t{number}-old")),
    ]);
    assert_eq!(
        host.agent_pane(STUB_TAB, &ours),
        Ok("session:stub/block:b".into())
    );
    fs::remove_dir_all(root).expect("cleanup");
    fs::remove_dir_all(path).expect("cleanup");
}

/// A reply to a running Rex agent: the route lists the tab's blocks once and reads the
/// agent from that listing; the send reads the block's label and state once more, then
/// pastes and submits. Nine Rex calls, each needed.
#[cfg(unix)]
#[test]
fn a_rex_reply_lists_the_tab_once_and_checks_the_agent_once_before_the_send() {
    let (path, profiles) = profiles();
    let (state, id, mut host, root, _) = rex_dispatched("reply-calls", &profiles);
    let task = state.get(id).expect("task").clone();
    rex_reports(&root, &["idle"], "2.1.318", None);
    fs::write(root.join("rex.log"), "").expect("log");
    let (route, check) = start_route_checked(&task, "you", HostKind::Rex, &mut host);
    assert_eq!(route, StartRoute::Plain);
    let route_log = rex_log(&root);
    let delivery = deliver_reply(&task, &check, "unblocked", Some("yes"), &mut host);
    assert_eq!(delivery, Some(Delivery::Sent));
    let log = rex_log(&root);
    let count = |text: &str| log.matches(text).count();
    assert_eq!(route_log.lines().count(), 4, "{route_log}");
    assert_eq!(count("window ls"), 1, "{log}");
    assert_eq!(count("block ls"), 2, "{log}");
    assert_eq!(count("program_status"), 2, "{log}");
    assert_eq!(count(" process"), 2, "{log}");
    assert_eq!(count("block.event"), 1, "{log}");
    assert_eq!(count("send-key"), 1, "{log}");
    assert_eq!(log.lines().count(), 9, "{log}");
    fs::remove_dir_all(root).expect("cleanup");
    fs::remove_dir_all(path).expect("cleanup");
}

#[cfg(unix)]
#[test]
fn a_rex_reply_checks_the_block_label_again_right_before_it_sends() {
    let (path, profiles) = profiles();
    let (state, id, mut host, root, _) = rex_dispatched("relabel", &profiles);
    let task = state.get(id).expect("task").clone();
    rex_reports(&root, &["idle"], "2.1.318", None);
    let (_, check) = start_route_checked(&task, "you", HostKind::Rex, &mut host);
    assert!(
        matches!(&check, AgentCheck::Running { name: Some(_), .. }),
        "{check:?}"
    );
    // The route's check sees this task's agent; another agent takes the block over before
    // the send. The delivery reads the label once, with the agent's status, right before
    // it would paste: that read refuses.
    fs::write(
        root.join("blocks.json"),
        r#"{"blocks":[{"block_id":"block:b","label":"t99-other","window_id":"window:w"}]}"#,
    )
    .expect("blocks");
    fs::write(root.join("rex.log"), "").expect("log");
    let delivery = deliver_reply(&task, &check, "unblocked", Some("yes"), &mut host);
    assert_eq!(delivery, Some(Delivery::NotInPane));
    let log = rex_log(&root);
    assert_eq!(log.matches("block ls").count(), 1, "one check: {log}");
    assert!(!log.contains("block.event"), "{log}");
    assert!(!log.contains("send-key"), "{log}");
    // A block taken over just after that read is past checking: what is read is what the
    // paste goes to, so the label is read nowhere earlier than the send's own check.
    fs::write(
        root.join("blocks.json"),
        r#"{"blocks":[{"block_id":"block:b","label":"t1-implementer","window_id":"window:w"}]}"#
            .replace(
                "t1-implementer",
                &agent_name(task.number.expect("n"), "implementer"),
            ),
    )
    .expect("blocks");
    fs::write(
        root.join("blocks.next"),
        r#"{"blocks":[{"block_id":"block:b","label":"t99-other","window_id":"window:w"}]}"#,
    )
    .expect("next");
    fs::write(root.join("rex.log"), "").expect("log");
    let delivery = deliver_reply(&task, &check, "unblocked", Some("yes"), &mut host);
    assert_eq!(delivery, Some(Delivery::Sent));
    let log = rex_log(&root);
    let (checked, sent) = (
        log.find("block ls").expect("checked"),
        log.find("block.event").expect("sent"),
    );
    assert!(
        checked < sent,
        "the check comes right before the send: {log}"
    );
    assert_eq!(log.matches("block ls").count(), 1, "{log}");
    fs::remove_dir_all(root).expect("cleanup");
    fs::remove_dir_all(path).expect("cleanup");
}

#[cfg(unix)]
#[test]
fn a_rex_relaunch_after_cleanup_checks_out_the_kept_branch_under_the_worktree_root() {
    let (path, profiles) = profiles();
    let (_, _, mut host, root, project) = rex_dispatched("kept-branch", &profiles);
    // A branch that survived a cleanup, with work on it.
    let git = |dir: &Path, args: &[&str]| {
        let output = Command::new("git")
            .arg("-C")
            .arg(dir)
            .args(args)
            .output()
            .expect("git");
        assert!(output.status.success(), "{args:?}: {output:?}");
        String::from_utf8_lossy(&output.stdout).trim().to_string()
    };
    git(&project, &["branch", "tsk/t7-kept"]);
    git(
        &project,
        &[
            "-c",
            "user.email=t@t",
            "-c",
            "user.name=t",
            "commit",
            "-q",
            "--allow-empty",
            "-m",
            "main moves on",
        ],
    );
    let tip = git(&project, &["rev-parse", "tsk/t7-kept"]);
    let created = host
        .create_worktree(&project, "tsk/t7-kept", Some("main"), "T7 Kept")
        .expect("checks out the existing branch");
    let expected = root.join("state/worktrees/repo/tsk-t7-kept");
    assert_eq!(
        created.path.canonicalize().expect("path"),
        expected.canonicalize().expect("expected")
    );
    assert_eq!(created.branch, "tsk/t7-kept");
    assert_eq!(
        git(&created.path, &["rev-parse", "HEAD"]),
        tip,
        "not the base"
    );
    assert_eq!(
        git(&created.path, &["symbolic-ref", "--short", "HEAD"]),
        "tsk/t7-kept"
    );
    fs::remove_dir_all(root).expect("cleanup");
    fs::remove_dir_all(path).expect("cleanup");
}

#[cfg(unix)]
#[test]
fn rex_cleanup_never_removes_a_worktree_off_the_dispatch_path_rule() {
    let (path, profiles) = profiles();
    let (state, id, mut host, root, project) = rex_dispatched("off-rule", &profiles);
    let task = state.get(id).expect("task");
    let mut record = task.dispatch.clone().expect("record");
    // Registered with git at the recorded path, but not where dispatch puts this branch.
    let moved = root.join("state/worktrees/repo/somewhere-else");
    let output = Command::new("git")
        .arg("-C")
        .arg(&project)
        .args(["worktree", "move", &record.worktree])
        .arg(&moved)
        .output()
        .expect("git");
    assert!(output.status.success(), "{output:?}");
    record.worktree = moved.to_string_lossy().into_owned();
    let inspection = host
        .inspect_cleanup_cached(&project, &record, HostKind::Rex)
        .expect("inspect");
    assert!(inspection.workspace_exists);
    assert!(!inspection.target_matches, "{inspection:?}");
    let plan = CleanupPlanRow {
        task_id: id,
        number: task.number.expect("number"),
        title: task.title.clone(),
        project: project.clone(),
        record,
        refs: CleanupRefs::Cached,
    };
    fs::write(root.join("rex.log"), "").expect("log");
    let error = clean_planned_with_host(&plan, HostKind::Rex, &mut host).expect_err("refused");
    assert_eq!(error, CleanupError::WorktreeMismatch);
    assert!(moved.is_dir(), "the worktree stays");
    assert!(!rex_log(&root).contains("session kill"));
    fs::remove_dir_all(root).expect("cleanup");
    fs::remove_dir_all(path).expect("cleanup");
}

#[cfg(unix)]
#[test]
fn a_rex_session_that_will_not_close_keeps_its_worktree() {
    let (path, profiles) = profiles();
    let (mut state, id, mut host, root, _) = rex_dispatched("kill-fails", &profiles);
    let worktree = PathBuf::from(&state.get(id).unwrap().dispatch.clone().unwrap().worktree);
    fs::write(root.join("kill-fails"), "").expect("kill-fails");
    let error = clean_with_host(&mut state, id, HostKind::Rex, &mut host).expect_err("kept");
    assert!(error.to_string().contains("server busy"), "{error}");
    assert!(worktree.is_dir(), "no removal under a running agent");
    assert!(!state.get(id).unwrap().dispatch.as_ref().unwrap().cleaned);
    fs::remove_dir_all(root).expect("cleanup");
    fs::remove_dir_all(path).expect("cleanup");
}

#[cfg(unix)]
#[test]
fn a_relaunch_types_nothing_into_a_shell_that_started_a_program_after_the_first_check() {
    let (path, profiles) = profiles();
    let (mut state, id, mut host, root, _) = rex_dispatched("turned-busy", &profiles);
    let worktree = PathBuf::from(&state.get(id).unwrap().dispatch.clone().unwrap().worktree);
    // The relaunch's first look finds the bare shell; by the send, a program runs there.
    rex_reports(&root, &[], "vim", Some(&worktree));
    fs::rename(root.join("process.json"), root.join("process.next")).expect("next");
    rex_reports(&root, &[], "zsh", Some(&worktree));
    fs::write(root.join("rex.log"), "").expect("log");
    let error = run_with_host(&mut state, id, &profiles, true, HostKind::Rex, &mut host)
        .expect_err("nothing typed");
    assert!(error.to_string().contains("vim runs in"), "{error}");
    let log = rex_log(&root);
    assert_eq!(log.matches(" process").count(), 2, "checked twice: {log}");
    assert!(!log.contains(" write "), "{log}");
    fs::remove_dir_all(root).expect("cleanup");
    fs::remove_dir_all(path).expect("cleanup");
}

#[test]
fn rex_worktrees_follow_the_dispatch_path_rule() {
    use super::super::host::follows_path_rule as rule;
    let project = Path::new("/repos/app");
    assert!(rule(
        project,
        "tsk/t12-fix",
        Path::new("/w/app/tsk-t12-fix")
    ));
    assert!(!rule(
        project,
        "tsk/t12-fix",
        Path::new("/w/other/tsk-t12-fix")
    ));
    assert!(!rule(
        project,
        "tsk/t12-fix",
        Path::new("/w/app/tsk-t13-fix")
    ));
    assert!(!rule(project, "tsk/t12-fix", Path::new("/repos/app")));
}

/// A task dispatched on `on`, through the fake host.
fn dispatched_on(on: HostKind) -> (PathBuf, AgentProfiles, DomainState, Uuid) {
    let (path, profiles) = profiles();
    let (mut state, id) = task();
    let mut fake = FakeHost {
        git: true,
        command_session: (on == HostKind::Rex)
            .then(|| Ok(("session:s1".into(), "session:s1/block:b1".into()))),
        ..FakeHost::default()
    };
    run_with_host(&mut state, id, &profiles, false, on, &mut fake).expect("dispatch");
    (path, profiles, state, id)
}

/// A Rex launch writes its launcher before the tab exists, under the worktree's
/// provisional id, then records the tab's session. A launcher whose login stage never
/// ran still holds the profile's `env` values: cleanup removes it under both ids.
#[test]
fn cleaning_a_rex_dispatch_removes_its_provisional_launcher() {
    let (path, _, mut state, id) = dispatched_on(HostKind::Rex);
    let record = state
        .get(id)
        .and_then(|task| task.dispatch.clone())
        .expect("record");
    let mut host = FakeHost {
        cleanup: Some(clean_inspection()),
        ..FakeHost::default()
    };
    clean_with_host(&mut state, id, HostKind::Rex, &mut host).expect("cleaned");
    assert_eq!(
        host.removed_launchers,
        [
            "session:s1".to_string(),
            format!("rex-pending:{}", record.worktree)
        ]
    );
    let record_after = state.get(id).and_then(|task| task.dispatch.clone());
    assert_eq!(
        record_after.map(|record| record.session),
        Some("session:s1".to_string()),
        "the record keeps the session its tab opened in"
    );
    fs::remove_dir_all(path).expect("cleanup");
}

#[test]
fn a_dispatch_records_the_host_it_launched_in() {
    for (on, host, session) in [
        (HostKind::Herdr, AgentHost::Herdr, "w9"),
        (HostKind::Rex, AgentHost::Rex, "session:s1"),
    ] {
        let (path, _, state, id) = dispatched_on(on);
        let record = state
            .get(id)
            .expect("task")
            .dispatch
            .clone()
            .expect("record");
        assert_eq!(record.host, host);
        assert_eq!(record.session, session);
        fs::remove_dir_all(path).expect("cleanup");
    }
}

#[test]
fn another_hosts_dispatch_is_never_asked_about_relaunched_cleaned_or_replied_to() {
    for (owner, running, label) in [
        (HostKind::Rex, HostKind::Herdr, "Rex"),
        (HostKind::Herdr, HostKind::Rex, "Herdr"),
    ] {
        let (path, profiles, mut state, id) = dispatched_on(owner);
        let owner_host = owner.agent_host().expect("hosted");
        let task = state.get(id).expect("task").clone();
        let mut host = FakeHost {
            git: true,
            pane_agent: Some(false),
            cleanup: Some(CleanupInspection {
                worktree_exists: true,
                target_matches: true,
                ..CleanupInspection::default()
            }),
            ..FakeHost::default()
        };

        // A start is plain: the running host never asks after another host's agent.
        let (route, check) = start_route_checked(&task, "you", running, &mut host);
        assert_eq!(route, StartRoute::Plain, "{label}: no relaunch is offered");
        assert_eq!(check, AgentCheck::OtherHost(owner_host));
        assert_eq!(
            (host.roots, host.agent_checks),
            (0, 0),
            "{label}: nothing asked"
        );

        // A reply is not sent, and says where the agent runs.
        let delivery = deliver_reply(&task, &check, "reply", Some("yes"), &mut host);
        assert_eq!(delivery, Some(Delivery::OtherHost(owner_host)));
        let message = delivery_message("started", "implementer", "reply", &delivery.unwrap());
        assert!(
            message.contains(&format!("dispatched in {label}")),
            "{message}"
        );

        // A relaunch refuses before anything is created.
        let error = run_with_host(&mut state, id, &profiles, true, running, &mut host)
            .expect_err("relaunch refuses");
        assert_eq!(error, DispatchError::OtherHost(owner_host));
        assert_eq!(error.code(), "other-host");
        assert!(error.to_string().contains(label), "{error}");
        assert_eq!(host.creates, 0);

        // Cleanup refuses before inspecting, and the record stays live.
        let error =
            clean_with_host(&mut state, id, running, &mut host).expect_err("cleanup refuses");
        assert_eq!(error, CleanupError::OtherHost(owner_host));
        assert_eq!(error.code(), "other-host");
        assert!(error.to_string().contains(label), "{error}");
        assert_eq!((host.removed_git, host.closed), (0, 0));
        assert!(!state.get(id).unwrap().dispatch.as_ref().unwrap().cleaned);

        // Outside any host nothing is asked either way: the start stays plain as before.
        let (_, check) = start_route_checked(&task, "you", HostKind::Standalone, &mut host);
        assert_eq!(check, AgentCheck::NoHost);
        fs::remove_dir_all(path).expect("cleanup");
    }
}

#[test]
fn a_cleaned_dispatch_from_another_host_relaunches_here() {
    let (path, profiles, mut state, id) = dispatched_on(HostKind::Rex);
    state
        .record_dispatch_cleaned(id, crate::domain::CleanupOutcome::Removed)
        .expect("cleaned");
    let mut host = FakeHost {
        git: true,
        ..FakeHost::default()
    };
    let result = run_with_host(&mut state, id, &profiles, true, HostKind::Herdr, &mut host)
        .expect("relaunch");
    assert_eq!(result.record.host, AgentHost::Herdr);
    assert_eq!(result.record.session, "w9");
    fs::remove_dir_all(path).expect("cleanup");
}

#[test]
fn a_failed_session_takes_the_worktree_and_launcher_back() {
    let (path, profiles) = profiles();
    let (mut state, id) = task();
    let mut host = FakeHost {
        git: true,
        command_session: Some(Err("rex down".into())),
        ..FakeHost::default()
    };
    let error = run_with_host(&mut state, id, &profiles, false, HostKind::Rex, &mut host)
        .expect_err("refused");
    assert!(error.to_string().contains("rex down"), "{error}");
    assert_eq!(host.removed_herdr, 1, "the worktree it created is removed");
    assert_eq!(host.removed_launchers.len(), 1);
    assert!(state.get(id).expect("task").dispatch.is_none());
    fs::remove_dir_all(path).expect("cleanup");
}

/// A Rex host after the first dispatch: what the fake reports for the recorded session.
fn rex_host(workspace_gone: bool) -> FakeHost {
    FakeHost {
        git: true,
        workspace_gone,
        command_session: Some(Ok(("session:s2".into(), "session:s2/block:b2".into()))),
        ..FakeHost::default()
    }
}

#[test]
fn a_rex_relaunch_types_into_the_shell_a_restart_left_in_its_session() {
    let (path, profiles, mut state, id) = dispatched_on(HostKind::Rex);
    let number = state.get(id).and_then(|task| task.number).expect("number");
    let mut host = rex_host(false);
    let result =
        run_with_host(&mut state, id, &profiles, true, HostKind::Rex, &mut host).expect("relaunch");
    assert!(host.sessions.is_empty(), "no new session opens");
    assert_eq!(result.record.session, "session:s1", "the session is kept");
    assert_eq!(
        host.labels,
        vec![("w9:p1".to_string(), format!("t{number}-implementer"))]
    );
    assert_eq!(host.runs.len(), 1);
    assert_eq!(host.runs[0].0, "w9:p1");
    assert!(
        host.runs[0].1.starts_with("/bin/sh \""),
        "{}",
        host.runs[0].1
    );
    assert!(result.naming.is_none(), "the block label names the agent");
    assert_eq!(host.creates, 0);
    fs::remove_dir_all(path).expect("cleanup");
}

#[test]
fn a_rex_relaunch_opens_a_new_session_on_the_kept_worktree_when_its_session_is_gone() {
    let (path, profiles, mut state, id) = dispatched_on(HostKind::Rex);
    let worktree = state.get(id).unwrap().dispatch.clone().unwrap().worktree;
    let mut host = rex_host(true);
    let result =
        run_with_host(&mut state, id, &profiles, true, HostKind::Rex, &mut host).expect("relaunch");
    assert_eq!(host.sessions.len(), 1);
    assert_eq!(host.sessions[0].1, PathBuf::from(&worktree));
    assert_eq!(result.record.session, "session:s2");
    assert_eq!(result.record.worktree, worktree);
    assert!(host.runs.is_empty(), "nothing is typed");
    assert_eq!(host.creates, 0, "the worktree is kept");
    fs::remove_dir_all(path).expect("cleanup");
}

#[test]
fn a_rex_relaunch_after_cleanup_recreates_the_worktree_in_a_new_session() {
    let (path, profiles, mut state, id) = dispatched_on(HostKind::Rex);
    let mut clean = FakeHost {
        command_session: Some(Ok(("session:s1".into(), "session:s1/block:b1".into()))),
        cleanup: Some(CleanupInspection {
            base_available: true,
            worktree_exists: true,
            workspace_exists: true,
            target_matches: true,
            ..CleanupInspection::default()
        }),
        ..FakeHost::default()
    };
    clean_with_host(&mut state, id, HostKind::Rex, &mut clean).expect("clean");
    let mut host = rex_host(true);
    let result =
        run_with_host(&mut state, id, &profiles, true, HostKind::Rex, &mut host).expect("relaunch");
    assert_eq!(host.creates, 1);
    assert_eq!(host.sessions.len(), 1);
    assert_eq!(result.record.session, "session:s2");
    assert!(!result.record.cleaned);
    fs::remove_dir_all(path).expect("cleanup");
}

#[test]
fn rex_cleanup_closes_the_session_then_removes_the_worktree_with_git() {
    let (path, _, mut state, id) = dispatched_on(HostKind::Rex);
    let mut host = FakeHost {
        command_session: Some(Ok(("session:s1".into(), "session:s1/block:b1".into()))),
        cleanup: Some(CleanupInspection {
            base_available: true,
            worktree_exists: true,
            workspace_exists: true,
            target_matches: true,
            ..CleanupInspection::default()
        }),
        ..FakeHost::default()
    };
    let result = clean_with_host(&mut state, id, HostKind::Rex, &mut host).expect("clean");
    assert_eq!(host.closed_ids, vec!["session:s1".to_string()]);
    assert_eq!(
        host.events,
        vec!["close", "git-remove"],
        "the session closes first"
    );
    assert_eq!((host.removed_git, host.removed_herdr), (1, 0));
    assert_eq!(result.workspace, WorkspaceCleanup::Removed);
    assert!(state.get(id).unwrap().dispatch.as_ref().unwrap().cleaned);

    // A dirty worktree refuses before the session closes.
    let (path2, _, mut state, id) = dispatched_on(HostKind::Rex);
    let mut host = FakeHost {
        command_session: Some(Ok(("session:s1".into(), "session:s1/block:b1".into()))),
        cleanup: Some(CleanupInspection {
            worktree_exists: true,
            workspace_exists: true,
            target_matches: true,
            dirty: true,
            ..CleanupInspection::default()
        }),
        ..FakeHost::default()
    };
    let error = clean_with_host(&mut state, id, HostKind::Rex, &mut host).expect_err("dirty");
    assert_eq!(error, CleanupError::DirtyWorktree);
    assert!(host.closed_ids.is_empty());
    assert_eq!(host.removed_git, 0);
    fs::remove_dir_all(path).expect("cleanup");
    fs::remove_dir_all(path2).expect("cleanup");
}

#[test]
fn windows_rex_launch_replace_add_and_type_use_powershell_launcher() {
    let (path, profiles) = profiles();
    let (mut state, id) = task();
    let number = state.get(id).and_then(|task| task.number).expect("number");
    let agent = format!("t{number}-implementer");
    let mut host = FakeHost {
        command_session: Some(Ok((
            "session:s1/window:w1".into(),
            "session:s1/block:b1".into(),
        ))),
        ..windows_host()
    };

    // PaneUse::New writes a .ps1 launcher and opens the tab with PowerShell directly.
    let result = run_with_host(&mut state, id, &profiles, false, HostKind::Rex, &mut host)
        .expect("windows rex dispatch");
    assert_eq!(result.record.session, "session:s1/window:w1");
    assert_eq!(result.naming, None);
    assert!(host.runs.is_empty());
    assert_eq!(host.launchers.len(), 1);
    let written = host.launcher_path(&host.launchers[0].0).expect("launcher");
    assert_eq!(
        written.extension().and_then(|ext| ext.to_str()),
        Some("ps1")
    );
    assert!(host.launchers[0].1.is_ascii());
    let ps = host
        .powershell_path()
        .expect("powershell")
        .to_string_lossy()
        .into_owned();
    let expected_cmd = vec![
        ps.clone(),
        "-NoProfile".to_string(),
        "-ExecutionPolicy".to_string(),
        "Bypass".to_string(),
        "-File".to_string(),
        written.to_string_lossy().into_owned(),
    ];
    let (label, worktree, command) = &host.sessions[0];
    assert_eq!(label, &agent);
    assert_eq!(worktree, Path::new("/tmp/worktree"));
    assert_eq!(command, &expected_cmd);

    // PaneUse::Replace replaces the exited block using PowerShell + .ps1 launcher.
    let mut replace_host = FakeHost {
        command_session: Some(Ok((
            "session:s1/window:w1".into(),
            "session:s1/block:b1".into(),
        ))),
        reuse: Some(Ok(Reuse::Replace("session:s1/block:b1".into()))),
        ..windows_host()
    };
    run_with_host(
        &mut state,
        id,
        &profiles,
        true,
        HostKind::Rex,
        &mut replace_host,
    )
    .expect("windows rex replace");
    let replace_launcher = replace_host
        .launcher_path(&replace_host.launchers[0].0)
        .expect("launcher");
    assert_eq!(replace_host.replaced.len(), 1);
    assert_eq!(
        replace_host.replaced[0].3,
        vec![
            ps.clone(),
            "-NoProfile".to_string(),
            "-ExecutionPolicy".to_string(),
            "Bypass".to_string(),
            "-File".to_string(),
            replace_launcher.to_string_lossy().into_owned(),
        ]
    );

    // PaneUse::Add adds a block beside an idle anchor using PowerShell + .ps1 launcher.
    let mut add_host = FakeHost {
        command_session: Some(Ok((
            "session:s1/window:w1".into(),
            "session:s1/block:b1".into(),
        ))),
        reuse: Some(Ok(Reuse::Add("session:s1/block:x1".into()))),
        ..windows_host()
    };
    run_with_host(
        &mut state,
        id,
        &profiles,
        true,
        HostKind::Rex,
        &mut add_host,
    )
    .expect("windows rex add");
    let add_launcher = add_host
        .launcher_path(&add_host.launchers[0].0)
        .expect("launcher");
    assert_eq!(add_host.added.len(), 1);
    assert_eq!(
        add_host.added[0].3,
        vec![
            ps,
            "-NoProfile".to_string(),
            "-ExecutionPolicy".to_string(),
            "Bypass".to_string(),
            "-File".to_string(),
            add_launcher.to_string_lossy().into_owned(),
        ]
    );

    // PaneUse::Type labels the bare shell pane and types the PowerShell launch line.
    let mut type_host = FakeHost {
        command_session: Some(Ok((
            "session:s1/window:w1".into(),
            "session:s1/block:b1".into(),
        ))),
        reuse: Some(Ok(Reuse::Type("session:s1/block:b1".into()))),
        ..windows_host()
    };
    run_with_host(
        &mut state,
        id,
        &profiles,
        true,
        HostKind::Rex,
        &mut type_host,
    )
    .expect("windows rex type");
    assert_eq!(
        type_host.labels,
        vec![("session:s1/block:b1".to_string(), agent)]
    );
    assert_eq!(type_host.runs.len(), 1);
    assert!(
        type_host.runs[0]
            .1
            .contains("-NoProfile -ExecutionPolicy Bypass -File \""),
        "{}",
        type_host.runs[0].1
    );
    assert!(
        type_host.runs[0].1.ends_with(".ps1\""),
        "{}",
        type_host.runs[0].1
    );
    fs::remove_dir_all(path).expect("cleanup");
}

/// Rex has the request when tsk stops waiting: the tab may open a moment later, its agent in the
/// worktree a plain failure would remove.
#[cfg(unix)]
#[test]
fn a_tab_rex_does_not_answer_for_in_time_may_still_open() {
    let (path, profiles) = profiles();
    let (_, _, _, root, project) = rex_dispatched("slow-tab", &profiles);
    let slow = root.join("slow-rex");
    // Written by another process: a file this one held open for writing may still be busy.
    let written = Command::new("sh")
        .args([
            "-c",
            "printf '#!/bin/sh\\nexec sleep 30\\n' > \"$0\" && chmod +x \"$0\"",
        ])
        .arg(&slow)
        .status()
        .expect("sh");
    assert!(written.success());
    let command = ["true".to_string()];
    let open = |program: &Path| {
        let timeout = std::time::Duration::from_millis(100);
        rex::open_tab_within(program, "session:s", "t1-x", &project, &command, timeout)
    };
    let error = open(&slow).expect_err("no answer");
    assert!(
        matches!(&error, OpenSessionError::Uncertain(reason)
            if reason.starts_with("rex timed out; a t1-x tab may still open in session:s")),
        "{error:?}"
    );
    let error = open(&root.join("no-rex")).expect_err("no rex");
    assert!(matches!(error, OpenSessionError::Failed(_)), "{error:?}");
    fs::remove_dir_all(root).expect("cleanup");
    fs::remove_dir_all(path).expect("cleanup");
}

/// The tab an interrupted launch opened is the one with its label whose agent runs in its
/// worktree. tsk never picks one it is not sure of.
#[cfg(unix)]
#[test]
fn the_tab_an_interrupted_launch_opened_is_new_and_the_only_one() {
    let root = std::env::temp_dir().join(format!("tsk-opened-tab-{}", Uuid::new_v4()));
    let worktree = root.join("worktree");
    fs::create_dir_all(&worktree).expect("root");
    let stub = rex_stub(&root, "t1-implementer");
    fs::write(
        root.join("sessions.json"),
        r#"{"sessions":[{"session_id":"session:stub"}]}"#,
    )
    .expect("sessions");
    let blocks = |blocks: &[(&str, &str, &str)]| {
        let blocks: Vec<_> = blocks
            .iter()
            .map(|(block, label, window)| {
                serde_json::json!({"block_id": block, "label": label, "window_id": window})
            })
            .collect();
        let listed = serde_json::json!({ "blocks": blocks }).to_string();
        fs::write(root.join("blocks.json"), listed).expect("blocks");
    };
    let opened = |before: &[&str]| {
        let before: Vec<_> = before.iter().map(|tab| tab.to_string()).collect();
        rex::opened_tab(&stub, "t1-implementer", &worktree, &before)
    };
    // What runs in each block, and where.
    let runs = |block: &str, process: serde_json::Value| {
        let file = root.join(format!("process-{block}.json"));
        fs::write(file, process.to_string()).expect("process");
    };
    let agent_in =
        |cwd: &Path| serde_json::json!({"foreground": {"pid": 5, "name": "claude", "cwd": cwd}});
    let inside = worktree.join("src");
    fs::create_dir_all(&inside).expect("worktree");
    for block in ["block:a", "block:b"] {
        runs(block, agent_in(&inside));
    }
    runs("block:c", agent_in(&root));
    let ours = "session:stub/window:1".to_string();

    blocks(&[("block:x", "t2-implementer", "window:9")]);
    assert_eq!(opened(&[]), Ok(None), "another task's tab");

    // A split of the agent's tab is still one tab.
    blocks(&[
        ("block:a", "t1-implementer", "window:1"),
        ("block:b", "t1-implementer", "window:1"),
    ]);
    assert_eq!(opened(&[]), Ok(Some(ours.clone())));
    // It was there before, in the session it has moved from since.
    assert_eq!(opened(&["session:old/window:1"]), Ok(None));

    blocks(&[
        ("block:a", "t1-implementer", "window:1"),
        ("block:c", "t1-implementer", "window:2"),
    ]);
    assert_eq!(opened(&[]), Ok(Some(ours)), "the one in the worktree");
    let theirs = "whether the interrupted launch opened the rex tab labelled t1-implementer \
                  (session:stub/window:2)";
    // Ours is closed, and another board's opened since; or Rex does not say where it runs.
    blocks(&[("block:c", "t1-implementer", "window:2")]);
    let nowhere = serde_json::json!({"foreground": {"pid": 5, "name": "login"}});
    for process in [agent_in(&root), nowhere] {
        runs("block:c", process);
        let error = opened(&[]).expect_err("not known to be ours");
        assert!(error.contains(theirs), "{error}");
        assert_eq!(opened(&["session:stub/window:2"]), Ok(None));
    }
    // Its agent ended: there is none to find.
    runs("block:c", serde_json::json!({"last_exit": {"code": 1}}));
    assert_eq!(opened(&[]), Ok(None));
    // Rex names a login wrapper first, and the agent it started after it.
    let login = serde_json::json!({"pid": 3, "name": "login"});
    let agent = serde_json::json!({"pid": 5, "name": "claude", "cwd": worktree});
    runs(
        "block:c",
        serde_json::json!({"foreground": login, "child": agent}),
    );
    assert_eq!(opened(&[]), Ok(Some("session:stub/window:2".into())));

    blocks(&[
        ("block:a", "t1-implementer", "window:1"),
        ("block:c", "t1-implementer", "window:2"),
    ]);
    let error = opened(&[]).expect_err("two in the worktree");
    assert!(
        error.contains("(session:stub/window:1, session:stub/window:2)"),
        "{error}"
    );

    fs::write(
        root.join("blocks.json"),
        r#"{"blocks":[{"block_id":"block:a","label":"t1-implementer"}]}"#,
    )
    .expect("blocks");
    let error = opened(&[]).expect_err("a tab without an id");
    assert!(error.contains("no readable tab"), "{error}");
    fs::remove_dir_all(root).expect("cleanup");
}
