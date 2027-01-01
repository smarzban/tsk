//! `placement = "split"` under Herdr, against a stand-in `herdr` that keeps workspaces and panes.

use std::fs;
use std::path::{Path, PathBuf};
use std::time::{Duration, Instant, SystemTime};

use uuid::Uuid;

use crate::agents::{AgentPlacement, AgentProfiles};
use crate::domain::{AgentHost, Dispatch, DomainState, ProvenanceOrigin, TaskScope};
use crate::store::TaskStore;

use super::super::launch::Created;
use super::super::*;
use super::kit::{git_ok, profiles_from};
use super::rex::rex_repo;

/// A pane is a file `panes/<id>` of its workspace, label, cwd and agent, and a workspace with a
/// worktree of its own a file `spaces/<id>` with that path.
const HERDR: &str = r#"#!/bin/sh
root=$(dirname "$0")
echo "$*" >> "$root/herdr.log"
fail() { echo "{\"error\":{\"code\":\"$1\",\"message\":\"$1\"}}" >&2; exit 1; }
[ -e "$root/fail-$1-$2" ] && fail "$(cat "$root/fail-$1-$2")"
next() { n=$(($(cat "$root/count" 2>/dev/null || echo 1) + 1)); echo $n > "$root/count"; }
read_pane() { IFS='|' read -r space label cwd agent < "$1"; }
pane() { printf '%s|%s|%s|%s\n' "$2" "$3" "$4" "$5" > "$root/panes/$1"; }
real() { [ -z "$1" ] || (cd "$1" 2>/dev/null && pwd -P); }
opened() {
  printf '{"result":{"workspace":{"workspace_id":"%s"},"root_pane":{"pane_id":"%s"},' "$1" "$2"
  printf '"worktree":{"path":"%s","branch":"%s"}}}' "$3" "$4"
}
case "$1 $2" in
"pane list")
  [ -z "$4" ] || [ -e "$root/spaces/$4" ] || fail workspace_not_found
  printf '{"result":{"panes":['
  sep=
  for file in "$root"/panes/*; do
    [ -e "$file" ] || continue
    read_pane "$file"
    [ -z "$4" ] || [ "$space" = "$4" ] || continue
    printf '%s{"pane_id":"%s","label":"%s","cwd":"%s"}' "$sep" "$(basename "$file")" "$label" "$cwd"
    sep=,
  done
  printf ']}}' ;;
"pane split")
  [ -e "$root/panes/$3" ] || fail pane_not_found
  read_pane "$root/panes/$3"
  next
  pane "w1:p$n" "$space" "" "$7" ""
  printf '{"result":{"pane":{"pane_id":"w1:p%s","workspace_id":"%s"}}}' "$n" "$space" ;;
"pane rename")
  read_pane "$root/panes/$3"
  pane "$3" "$space" "$4" "$cwd" "$agent" ;;
"pane get")
  [ -e "$root/panes/$3" ] || fail pane_not_found
  read_pane "$root/panes/$3"
  printf '{"result":{"pane":{"label":"%s","cwd":"%s","workspace_id":"%s"}}}' "$label" "$cwd" "$space" ;;
"pane close") rm "$root/panes/$3" 2>/dev/null || fail pane_not_found ;;
"agent get")
  read_pane "$root/panes/$3"
  [ -n "$agent" ] || fail agent_not_found
  [ "$agent" != unnamed ] || { echo '{"result":{"agent":{}}}'; exit; }
  printf '{"result":{"agent":{"name":"%s"}}}' "$agent" ;;
"worktree create" | "worktree open")
  project=$4 branch=$6 path=$8 base=${10}
  if [ "$2" = open ]; then
    path=$6 branch=
  else
    git -C "$project" worktree add -q -b "$branch" "$path" "$base" || fail git
  fi
  # A workspace that is open on that path already is used again, with whoever is in it.
  for file in "$root"/spaces/*; do
    [ "$(real "$(cat "$file")")" = "$(real "$path")" ] || continue
    for first in "$root"/panes/*; do
      read_pane "$first"
      [ "$space" = "$(basename "$file")" ] || continue
      opened "$space" "$(basename "$first")" "$path" "$branch"
      exit
    done
  done
  next
  echo "$path" > "$root/spaces/w$n"
  pane "w$n:p1" "w$n" "" "$path" ""
  opened "w$n" "w$n:p1" "$path" "$branch" ;;
"workspace create")
  next
  echo "$4" > "$root/spaces/w$n"
  pane "w$n:p1" "w$n" "" "$4" ""
  opened "w$n" "w$n:p1" "$4" "" ;;
"worktree list")
  printf '{"result":{"worktrees":['
  sep=
  for file in "$root"/spaces/*; do
    printf '%s{"path":"%s","open_workspace_id":"%s"}' "$sep" "$(cat "$file")" "$(basename "$file")"
    sep=,
  done
  printf ']}}' ;;
"worktree remove")
  git -C "$root/repo" worktree remove "$(cat "$root/spaces/$4")" || fail git
  rm "$root/spaces/$4" ;;
esac
"#;

const AGENT: &str = "t1-implementer";

struct Board {
    root: PathBuf,
    project: PathBuf,
    profiles: AgentProfiles,
    state: DomainState,
    host: SystemDispatchHost,
}

impl Drop for Board {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.root);
    }
}

impl Board {
    /// tsk in the pane `w1:p1` of the workspace `w1`, with agents that open by `placement`.
    fn new(name: &str, placement: &str) -> Self {
        let (root, project) = rex_repo(&format!("herdr-{name}"));
        for directory in ["panes", "spaces", "state"] {
            fs::create_dir_all(root.join(directory)).expect("directory");
        }
        let herdr = root.join("herdr");
        crate::test_stub::write_stub(&herdr, HERDR, 0o755);
        fs::write(root.join("spaces/w1"), "").expect("workspace");
        let host = SystemDispatchHost::in_state_dir(root.join("state"))
            .on(HostKind::Herdr)
            .with_herdr(herdr)
            .in_herdr(here());
        let board = Self {
            profiles: placing(placement),
            root,
            project,
            state: DomainState::new(),
            host,
        };
        board.pane("w1:p1", "w1", "tsk", &board.project, "");
        board
    }

    fn task(&mut self, title: &str) -> Uuid {
        let scope = TaskScope::Project {
            path: self.project.to_string_lossy().into_owned(),
        };
        let assignee = Some("implementer".into());
        let by = ProvenanceOrigin::Manual;
        let id = self
            .state
            .create_assigned(title, None, scope, by, None, assignee)
            .expect("task");
        self.state.set_base(id, Some("main".into())).expect("base");
        self.state.assign_numbers_for_persistence();
        self.save();
        id
    }

    fn save(&mut self) {
        let store = TaskStore::new(self.root.join("state"));
        store.save(&self.state).expect("save");
    }

    fn dispatch(&mut self, id: Uuid, again: bool) -> Result<Dispatch, String> {
        fs::write(self.root.join("herdr.log"), "").expect("log");
        let (state, profiles, host) = (&mut self.state, &self.profiles, &mut self.host);
        let launched = run_with_host(state, id, profiles, again, HostKind::Herdr, host);
        self.save();
        launched
            .map(|launched| launched.record)
            .map_err(|error| error.to_string())
    }

    /// A board with one dispatched task, whose agent Herdr detected.
    fn dispatched(name: &str, placement: &str) -> (Self, Uuid, Dispatch) {
        let mut board = Self::new(name, placement);
        let id = board.task("one");
        let record = board.dispatch(id, false).expect("dispatch");
        let pane = record.session.rsplit('/').next().expect("pane");
        if placement == "split" {
            board.runs(pane, AGENT, &record);
        }
        (board, id, record)
    }

    fn pane(&self, id: &str, space: &str, label: &str, cwd: &Path, agent: &str) {
        let pane = format!("{space}|{label}|{}|{agent}\n", cwd.display());
        fs::write(self.root.join("panes").join(id), pane).expect("pane");
    }

    fn runs(&self, pane: &str, agent: &str, record: &Dispatch) {
        self.pane(pane, "w1", agent, Path::new(&record.worktree), agent);
    }

    fn panes(&self) -> Vec<String> {
        let mut panes: Vec<_> = fs::read_dir(self.root.join("panes"))
            .expect("panes")
            .map(|pane| pane.expect("pane").file_name().into_string().expect("id"))
            .collect();
        panes.sort();
        panes
    }

    /// The calls that changed something, since the last dispatch.
    fn changes(&self) -> Vec<String> {
        let log = fs::read_to_string(self.root.join("herdr.log")).expect("log");
        let reads = ["pane list", "pane get", "agent get", "worktree list"];
        log.lines()
            .filter(|call| !reads.iter().any(|read| call.starts_with(read)))
            .map(str::to_string)
            .collect()
    }

    fn fails(&self, call: &str, on: bool) {
        let flag = self.root.join(format!("fail-{call}"));
        match on {
            true => fs::write(flag, "refused").expect("flag"),
            false => fs::remove_file(flag).expect("flag"),
        }
    }

    fn check(&mut self, id: Uuid) -> AgentCheck {
        let task = self.state.get(id).expect("task").clone();
        start_route_checked(&self.state, &task, "you", HostKind::Herdr, &mut self.host).1
    }

    fn is_gone(&mut self, id: Uuid) -> bool {
        let task = self.state.get(id).expect("task").clone();
        let route = start_route(&self.state, &task, "you", HostKind::Herdr, &mut self.host);
        matches!(route, StartRoute::AgentGone { .. })
    }

    fn clean(&mut self, id: Uuid) -> CleanupResult {
        fs::write(self.root.join("herdr.log"), "").expect("log");
        let cleaned = clean_with_host(&mut self.state, id, HostKind::Herdr, &mut self.host);
        self.save();
        cleaned.expect("clean")
    }

    /// Take back a launch of the first task that made `created`.
    fn undo(&mut self, record: &Dispatch, created: Created) -> Option<LeftBehind> {
        let undo = LaunchUndo {
            project: self.project.clone(),
            created,
            resumed: false,
        };
        undo_launch(&mut self.host, 1, record, &undo)
    }

    /// The agent of `id` may still run: nothing starts beside it, and nothing is taken from it.
    fn stays_unsure(&mut self, id: Uuid, record: &Dispatch, case: &str) {
        let found = self.check(id);
        assert!(
            matches!(found, AgentCheck::Unreachable { .. }),
            "{case}: {found:?}"
        );
        let panes = self.panes();
        self.dispatch(id, true).expect_err(case);
        clean_with_host(&mut self.state, id, HostKind::Herdr, &mut self.host).expect_err(case);
        let left = self
            .undo(record, Created::Worktree { branch_from: None })
            .expect(case);
        assert!(left.workspace_open, "{case}: {left:?}");
        assert_eq!(self.changes(), Vec::<String>::new(), "{case}");
        assert_eq!(self.panes(), panes, "{case}");
        assert!(Path::new(&record.worktree).exists(), "{case}");
    }

    /// Have the second task's agent open as a pane of the workspace `w2` that the first one has.
    fn split_in_w2(&mut self) -> (Uuid, Dispatch) {
        self.profiles = placing("split");
        self.host = self.host.clone().in_herdr(HerdrHere {
            workspace: Some("w2".into()),
            pane: Some("w2:p1".into()),
        });
        let id = self.task("two");
        let record = self.dispatch(id, false).expect("dispatch");
        assert_eq!(record.session, "w2/w1:p3");
        (id, record)
    }

    fn has_branch(&self, branch: &str) -> bool {
        !git_ok(&self.project, &["branch", "--list", branch]).is_empty()
    }

    /// What an interrupted launch of the task noted last, `stage` being how far it got.
    fn interrupted(&self, id: Uuid, stage: LaunchStage, record: &Dispatch) {
        self.interrupted_with(id, stage, record, true, None);
    }

    fn interrupted_with(
        &self,
        id: Uuid,
        stage: LaunchStage,
        record: &Dispatch,
        shares_tab: bool,
        tabs_before: Option<Vec<String>>,
    ) {
        let (claim, _) = LaunchClaim::take(&self.root.join("state"), id).expect("claim");
        let mut record = record.clone();
        record.at = SystemTime::now() - Duration::from_secs(3600);
        claim
            .note(&LaunchNote {
                stage,
                project: self.project.clone(),
                replaces: None,
                record,
                agent: AGENT.into(),
                launcher: String::new(),
                naming: None,
                tabs_before,
                shares_tab,
                undo: None,
            })
            .expect("note");
    }

    /// The task as it was before its dispatch, which nothing recorded.
    fn forget_dispatch(&mut self) -> Uuid {
        self.state = DomainState::new();
        for store in ["tsk.json", "tsk.json.1"] {
            let _ = fs::remove_file(self.root.join("state").join(store));
        }
        self.task("one")
    }
}

fn here() -> HerdrHere {
    HerdrHere {
        workspace: Some("w1".into()),
        pane: Some("w1:p1".into()),
    }
}

fn placing(placement: &str) -> AgentProfiles {
    profiles_from(&format!(
        "[agent.implementer]\ncommand = [\"runner\"]\nplacement = \"{placement}\"\n"
    ))
}

#[test]
fn a_split_opens_a_pane_beside_tsk_and_records_that_pane() {
    let (board, _, record) = Board::dispatched("open", "split");
    assert_eq!(record.session, "w1/w1:p2");
    assert_eq!(record.host, AgentHost::Herdr);
    assert_eq!(AgentHost::noun_of(&record.session), "pane");
    let calls = board.changes();
    let split = format!(
        "pane split w1:p1 --direction right --cwd {} --no-focus",
        record.worktree
    );
    assert_eq!(calls[..2], [split, format!("pane rename w1:p2 {AGENT}")]);
    assert!(calls[2].starts_with("pane run w1:p2 /bin/sh "), "{calls:?}");
    assert_eq!(calls.len(), 3, "{calls:?}");
    assert!(Path::new(&record.worktree).join(".git").is_file());
    assert!(board.has_branch(&record.branch));
}

#[test]
fn a_tab_or_a_minimized_agent_gets_a_workspace_as_before() {
    for placement in ["tab", "minimized"] {
        let (mut board, id, record) = Board::dispatched("tab", placement);
        assert_eq!(record.session, "w2", "{placement}");
        let calls = board.changes();
        assert!(calls[0].starts_with("worktree create --cwd "), "{calls:?}");
        assert!(calls[1].starts_with("pane run w2:p1 "), "{calls:?}");
        assert_eq!(calls.len(), 2, "{calls:?}");
        let cleaned = board.clean(id);
        assert_eq!(cleaned.workspace, WorkspaceCleanup::Removed);
        assert_eq!(board.changes(), ["worktree remove --workspace w2"]);
    }
}

#[test]
fn only_a_split_from_a_known_herdr_pane_is_one() {
    use AgentPlacement::{Minimized, Split, Tab};
    let host = || SystemDispatchHost::in_state_dir("/unused").on(HostKind::Herdr);
    assert_eq!(host().in_herdr(here()).placement(Split), Split);
    assert_eq!(host().in_herdr(here()).placement(Minimized), Tab);
    assert_eq!(host().in_herdr(here()).serving().placement(Split), Tab);
    assert_eq!(host().placement(Split), Tab);
    for missing in [true, false] {
        let mut here = here();
        match missing {
            true => here.workspace = None,
            false => here.pane = None,
        }
        assert_eq!(host().in_herdr(here).placement(Split), Tab);
    }
}

#[test]
fn cleanup_closes_the_agents_pane_and_its_reviewers_and_nothing_else() {
    let (mut board, id, record) = Board::dispatched("clean", "split");
    let worktree = Path::new(&record.worktree);
    board.pane("w1:p5", "w1", "review-t1-pi", worktree, "");
    // Another board's task of the same number, and a pane without a name.
    board.pane("w1:p6", "w1", "review-t1-pi", Path::new("/elsewhere"), "");
    board.pane("w1:p7", "w1", AGENT, Path::new("/elsewhere"), AGENT);
    board.pane("w1:p8", "w1", "", &board.project, "");
    let cleaned = board.clean(id);
    assert_eq!(cleaned.workspace, WorkspaceCleanup::Removed);
    assert_eq!(cleaned.worktree, WorktreeCleanup::Removed);
    assert_eq!(cleaned.branch, BranchCleanup::Removed);
    assert_eq!(board.changes(), ["pane close w1:p5", "pane close w1:p2"]);
    assert_eq!(board.panes(), ["w1:p1", "w1:p6", "w1:p7", "w1:p8"]);
    assert!(!worktree.exists());
}

#[test]
fn a_pane_that_took_the_agents_id_is_never_closed() {
    for label in ["", "t9-implementer"] {
        let (mut board, id, _) = Board::dispatched("reused", "split");
        board.pane("w1:p2", "w1", label, &board.project, "");
        assert!(board.is_gone(id), "{label}");
        let cleaned = board.clean(id);
        assert_eq!(cleaned.workspace, WorkspaceCleanup::Missing);
        assert_eq!(board.changes(), Vec::<String>::new());
    }
}

#[test]
fn uncommitted_work_keeps_the_pane_and_the_worktree() {
    let (mut board, id, record) = Board::dispatched("dirty", "split");
    fs::write(Path::new(&record.worktree).join("new.txt"), "work").expect("file");
    let error = clean_with_host(&mut board.state, id, HostKind::Herdr, &mut board.host);
    assert_eq!(error, Err(CleanupError::DirtyWorktree));
    assert_eq!(board.panes(), ["w1:p1", "w1:p2"]);
}

#[test]
fn the_agent_is_found_by_its_name_and_a_reply_reaches_it() {
    let (mut board, id, record) = Board::dispatched("reply", "split");
    let found = board.check(id);
    assert!(
        matches!(&found, AgentCheck::Running { pane, .. } if pane == "w1:p2"),
        "{found:?}"
    );
    let task = board.state.get(id).expect("task").clone();
    let sent = deliver_reply(&task, &found, "reply", Some("go on"), &mut board.host);
    assert_eq!(sent, Some(Delivery::Sent));
    assert!(board
        .changes()
        .contains(&"agent prompt w1:p2 [tsk T1 reply] go on".to_string()));
    // Herdr numbered the pane anew: its name and worktree still tell.
    fs::remove_file(board.root.join("panes/w1:p2")).expect("pane");
    board.runs("w1:p4", AGENT, &record);
    let found = board.check(id);
    assert!(matches!(found, AgentCheck::Running { pane, .. } if pane == "w1:p4"));
}

#[test]
fn a_reviewer_finds_the_agents_own_pane() {
    let (mut board, _, record) = Board::dispatched("beside", "split");
    let worktree = Path::new(&record.worktree);
    let label = "review-t1-pi";
    board.pane("w1:p9", "w1", label, Path::new("/elsewhere"), "");
    let session = &record.session;
    let opened = board
        .host
        .open_review_pane_beside(session, Some(AGENT), label, worktree, None)
        .expect("reviewer");
    let split = format!(
        "pane split w1:p2 --direction right --cwd {} --no-focus",
        record.worktree
    );
    assert!(board.changes().contains(&split), "{:?}", board.changes());
    let found = board.host.labelled_review_pane(&record, label);
    let found = found.expect("lookup").expect("its own reviewer");
    assert_eq!(found.pane_id, opened);
}

#[test]
fn a_host_that_cannot_answer_never_reads_as_a_gone_agent() {
    let (mut board, id, _) = Board::dispatched("silent", "split");
    board.fails("pane-list", true);
    let found = board.check(id);
    assert!(matches!(found, AgentCheck::Unreachable { .. }), "{found:?}");
    assert!(board.dispatch(id, true).is_err());
    assert_eq!(board.changes(), Vec::<String>::new());
}

#[test]
fn a_relaunch_types_into_the_agents_pane_or_opens_another_split() {
    let (mut board, id, first) = Board::dispatched("again", "split");
    let worktree = Path::new(&first.worktree);
    // The agent exited, and its shell is left.
    board.pane("w1:p2", "w1", AGENT, worktree, "");
    let record = board.dispatch(id, true).expect("relaunch");
    assert_eq!(record.session, first.session);
    let calls = board.changes();
    assert!(calls[0].starts_with("pane run w1:p2 "), "{calls:?}");
    assert_eq!(calls.len(), 1, "{calls:?}");
    // Its pane is closed, but not its reviewer's.
    fs::remove_file(board.root.join("panes/w1:p2")).expect("pane");
    board.pane("w1:p5", "w1", "review-t1-pi", worktree, "");
    let record = board.dispatch(id, true).expect("relaunch");
    assert_eq!(record.session, "w1/w1:p3");
    assert_eq!(record.worktree, first.worktree);
    assert_eq!(board.panes(), ["w1:p1", "w1:p3"]);
    // And after a cleanup, on the branch that it kept.
    board.clean(id);
    let record = board.dispatch(id, true).expect("relaunch");
    assert_eq!(record.session, "w1/w1:p4");
    assert_eq!(board.panes(), ["w1:p1", "w1:p4"]);
}

#[test]
fn a_split_that_does_not_open_leaves_nothing_behind() {
    for call in ["pane-split", "pane-rename", "pane-run"] {
        let mut board = Board::new("fails", "split");
        let id = board.task("one");
        board.fails(call, true);
        let error = board.dispatch(id, false).expect_err("refused");
        assert!(error.contains("refused"), "{call}: {error}");
        assert_eq!(board.panes(), ["w1:p1"], "{call}");
        assert!(!board.has_branch("tsk/t1-one"), "{call}");
        assert!(board.state.get(id).expect("task").dispatch.is_none());
        board.fails(call, false);
        board.dispatch(id, false).expect("dispatch");
    }
}

#[test]
fn an_unrecorded_split_is_taken_back_as_its_pane_alone() {
    let (mut board, _, record) = Board::dispatched("undo", "split");
    assert_eq!(
        board.undo(&record, Created::Worktree { branch_from: None }),
        None
    );
    assert_eq!(board.panes(), ["w1:p1"]);
    assert!(!Path::new(&record.worktree).exists());
}

#[test]
fn an_interrupted_split_is_picked_up_without_a_workspace() {
    // It stopped before its pane opened, before it noted the open pane, after that, and with the
    // agent started.
    for (stage, open, noted, agent) in [
        (LaunchStage::Creating, false, false, ""),
        (LaunchStage::Creating, true, false, ""),
        (LaunchStage::Created, true, true, ""),
        (LaunchStage::Launching, true, true, AGENT),
    ] {
        let (mut board, _, mut record) = Board::dispatched("interrupted", "split");
        let worktree = PathBuf::from(&record.worktree);
        board.pane("w1:p2", "w1", AGENT, &worktree, agent);
        if !open {
            fs::remove_file(board.root.join("panes/w1:p2")).expect("pane");
        }
        if !noted {
            record.session = String::new();
        }
        let id = board.forget_dispatch();
        board.interrupted(id, stage, &record);
        let picked = board.dispatch(id, false).expect("dispatch");
        let expected = if open { "w1/w1:p2" } else { "w1/w1:p3" };
        assert_eq!(picked.session, expected, "{stage:?}");
        let resolved = |path: &str| Path::new(path).canonicalize().expect("worktree");
        assert_eq!(
            resolved(&picked.worktree),
            resolved(&record.worktree),
            "{stage:?}"
        );
        let ran = board
            .changes()
            .iter()
            .any(|call| call.starts_with("pane run"));
        assert_eq!(ran, agent.is_empty(), "{stage:?}");
        assert_eq!(board.panes().len(), 2, "{stage:?}");
    }
}

#[test]
fn a_workspace_that_holds_another_tasks_agent_stays_open() {
    let (mut board, id, record) = Board::dispatched("shared", "tab");
    assert_eq!(record.session, "w2");
    board.pane("w2:p1", "w2", AGENT, Path::new(&record.worktree), AGENT);
    let other = "t9-implementer";
    board.pane("w2:p2", "w2", other, Path::new("/elsewhere"), other);
    let cleaned = board.clean(id);
    assert_eq!(cleaned.worktree, WorktreeCleanup::Removed);
    assert_eq!(board.changes(), ["pane close w2:p1"]);
    assert_eq!(board.panes(), ["w1:p1", "w2:p2"]);
    let left = cleaned.workspace_warning.expect("says what stays");
    assert!(
        left.contains("w2 stays open") && left.contains(other),
        "{left}"
    );
}

#[test]
fn another_tasks_agent_is_never_taken_for_the_one_that_left() {
    let (mut board, id, _) = Board::dispatched("neighbour", "tab");
    fs::remove_file(board.root.join("panes/w2:p1")).expect("pane");
    let other = "t9-implementer";
    board.pane("w2:p2", "w2", other, Path::new("/elsewhere"), other);
    assert!(board.is_gone(id));
    // One that does not start leaves no pane.
    board.fails("pane-run", true);
    board.dispatch(id, true).expect_err("refused");
    assert_eq!(board.panes(), ["w1:p1", "w2:p2"]);
    board.fails("pane-run", false);
    let record = board.dispatch(id, true).expect("relaunch");
    assert_eq!(record.session, "w2");
    let calls = board.changes();
    assert!(calls[0].starts_with("pane split w2:p2 "), "{calls:?}");
    assert_eq!(calls[1], format!("pane rename w1:p4 {AGENT}"));
    assert!(calls[2].starts_with("pane run w1:p4 "), "{calls:?}");
    assert_eq!(calls.len(), 3, "{calls:?}");
}

#[test]
fn a_pane_that_lost_the_agents_name_is_neither_gone_nor_closed() {
    // Herdr never detected the agent, or forgot its name in a restart.
    for agent in ["", "unnamed", "mine"] {
        let (mut board, id, record) = Board::dispatched("renamed", "split");
        board.pane("w1:p2", "w1", "mine", Path::new(&record.worktree), agent);
        board.stays_unsure(id, &record, agent);
        // Another pane of that name does not settle it.
        board.pane("w1:p7", "w1", AGENT, Path::new(&record.worktree), "");
        board.stays_unsure(id, &record, agent);
    }
}

#[test]
fn a_pane_that_moved_to_another_workspace_is_not_gone() {
    for workspace_closed in [false, true] {
        for label in [AGENT, "mine"] {
            let (mut board, id, record) = Board::dispatched("moved", "split");
            board.pane("w1:p2", "w9", label, Path::new(&record.worktree), "");
            if workspace_closed {
                fs::remove_file(board.root.join("spaces/w1")).expect("workspace");
            }
            board.stays_unsure(id, &record, label);
            // What has the id there may be another task's.
            board.pane("w1:p2", "w9", "t9-implementer", Path::new("/elsewhere"), "");
            assert!(board.is_gone(id));
        }
    }
}

#[test]
fn only_a_pane_that_herdr_does_not_have_is_gone() {
    let (mut board, id, record) = Board::dispatched("no-pane", "split");
    fs::remove_file(board.root.join("panes/w1:p2")).expect("pane");
    // It fails with a code of its own, which says nothing about the pane.
    board.fails("pane-get", true);
    assert!(!board.is_gone(id));
    board.stays_unsure(id, &record, "refused");
    board.fails("pane-get", false);
    assert!(board.is_gone(id));
}

/// Saying that it was taken back would let the next dispatch start a second agent.
#[test]
fn a_launch_whose_pane_nothing_ties_to_it_is_not_said_to_be_taken_back() {
    let (mut board, _, record) = Board::dispatched("undo-unsure", "tab");
    board.pane("w2:p1", "w2", "", Path::new("/elsewhere"), "");
    let other = "t9-implementer";
    board.pane("w2:p2", "w2", other, Path::new("/elsewhere"), other);
    fs::write(board.root.join("herdr.log"), "").expect("log");
    let left = board.undo(&record, Created::Workspace).expect("left");
    assert!(left.workspace_open, "{left:?}");
    assert!(
        left.what
            .contains("cannot tell which pane this launch opened"),
        "{left:?}"
    );
    assert_eq!(board.changes(), Vec::<String>::new());
}

#[test]
fn a_launch_is_taken_back_while_the_store_cannot_be_read() {
    let (mut board, _, record) = Board::dispatched("unreadable", "tab");
    fs::write(board.root.join("herdr.log"), "").expect("log");
    fs::write(board.root.join("state/tsk.json"), "{\"version\": 9999}").expect("store");
    assert!(TaskStore::new(board.root.join("state")).load().is_err());
    // A pane that opened there meanwhile is known by its label.
    let other = "t9-implementer";
    board.pane("w2:p1", "w2", AGENT, Path::new(&record.worktree), AGENT);
    board.pane("w2:p2", "w2", other, Path::new("/elsewhere"), other);
    assert_eq!(board.undo(&record, Created::Workspace), None);
    assert_eq!(board.changes(), ["pane close w2:p1"]);
    fs::remove_file(board.root.join("panes/w2:p2")).expect("pane");
    assert_eq!(board.undo(&record, Created::Workspace), None);
    assert_eq!(board.changes()[1..], ["workspace close w2"]);
}

#[test]
fn a_planner_that_was_relaunched_beside_its_builder_is_cleaned_alone() {
    let (mut board, id, record) = Board::dispatched("planner", "tab");
    let (_, split) = board.split_in_w2();
    let builder = "t2-implementer";
    board.pane("w1:p3", "w2", builder, Path::new(&split.worktree), builder);
    fs::remove_file(board.root.join("panes/w2:p1")).expect("pane");
    let again = board.dispatch(id, true).expect("relaunch");
    assert_eq!(again.session, "w2");
    assert_eq!(board.panes(), ["w1:p1", "w1:p3", "w1:p4"]);
    let cleaned = board.clean(id);
    assert_eq!(cleaned.worktree, WorktreeCleanup::Removed);
    assert_eq!(board.changes(), ["pane close w1:p4"]);
    assert_eq!(board.panes(), ["w1:p1", "w1:p3"]);
    assert!(!Path::new(&record.worktree).exists());
    assert!(Path::new(&split.worktree).exists());
}

#[test]
fn a_launch_whose_pane_id_is_another_tasks_by_now_is_taken_back() {
    let (mut board, _, record) = Board::dispatched("undo-reused", "split");
    let other = "t9-implementer";
    board.pane("w1:p2", "w1", other, Path::new("/elsewhere"), other);
    assert_eq!(
        board.undo(&record, Created::Worktree { branch_from: None }),
        None
    );
    assert_eq!(board.panes(), ["w1:p1", "w1:p2"]);
    assert!(!Path::new(&record.worktree).exists());
}

#[test]
fn a_workspace_stays_open_for_a_renamed_pane_that_the_board_has_on_record() {
    let (mut board, id, record) = Board::dispatched("on-record", "tab");
    board.pane("w2:p1", "w2", AGENT, Path::new(&record.worktree), AGENT);
    let (other, split) = board.split_in_w2();
    board.pane("w1:p3", "w2", "mine", Path::new(&split.worktree), "unnamed");
    let cleaned = board.clean(id);
    assert_eq!(cleaned.worktree, WorktreeCleanup::Removed);
    assert_eq!(board.changes(), ["pane close w2:p1"]);
    let left = cleaned.workspace_warning.expect("says what stays");
    assert!(left.contains("T2 in pane w1:p3"), "{left}");
    assert!(Path::new(&split.worktree).exists());
    board.pane(
        "w1:p3",
        "w2",
        "t2-implementer",
        Path::new(&split.worktree),
        "",
    );
    board.clean(other);
    assert_eq!(board.panes(), ["w1:p1"]);
}

#[test]
fn a_relaunch_never_types_into_a_renamed_pane_of_another_task() {
    let (mut board, id, _) = Board::dispatched("renamed-neighbour", "tab");
    let (_, split) = board.split_in_w2();
    board.pane("w1:p3", "w2", "mine", Path::new(&split.worktree), "");
    fs::remove_file(board.root.join("panes/w2:p1")).expect("pane");
    board.dispatch(id, true).expect("relaunch");
    let calls = board.changes();
    assert!(calls[0].starts_with("pane split w1:p3 "), "{calls:?}");
    assert!(calls[2].starts_with("pane run w1:p4 "), "{calls:?}");
}

#[test]
fn a_listing_that_fails_leaves_a_plain_workspace_as_it_is() {
    let (mut board, id, record) = Board::dispatched("no-list", "tab");
    fs::write(board.root.join("herdr.log"), "").expect("log");
    board.fails("pane-list", true);
    let error = clean_with_host(&mut board.state, id, HostKind::Herdr, &mut board.host);
    assert!(matches!(error, Err(CleanupError::Host(_))), "{error:?}");
    let left = board.undo(&record, Created::Workspace).expect("left");
    assert!(left.workspace_open, "{left:?}");
    assert_eq!(board.changes(), Vec::<String>::new());
    assert!(Path::new(&record.worktree).exists());
    // One that Herdr does not have shares nothing: it is closed and removed as ever.
    fs::write(board.root.join("fail-pane-list"), "workspace_not_found").expect("flag");
    assert_eq!(board.undo(&record, Created::Workspace), None);
    assert_eq!(board.changes(), ["workspace close w2"]);
    board.clean(id);
    assert_eq!(board.changes(), ["worktree remove --workspace w2"]);
}

#[test]
fn cleanup_closes_every_pane_that_a_launch_left_in_the_worktree() {
    let (mut board, id, record) = Board::dispatched("twice", "split");
    board.pane("w1:p7", "w1", AGENT, Path::new(&record.worktree), "");
    board.clean(id);
    assert_eq!(board.changes(), ["pane close w1:p7", "pane close w1:p2"]);
    assert_eq!(board.panes(), ["w1:p1"]);
}

#[test]
fn a_cleanup_finds_the_pane_that_an_interrupted_launch_did_not_note() {
    let (mut board, _, mut record) = Board::dispatched("unnoted", "split");
    let worktree = PathBuf::from(&record.worktree);
    board.pane("w1:p2", "w1", AGENT, &worktree, "");
    record.session = String::new();
    let id = board.forget_dispatch();
    board.interrupted(id, LaunchStage::Creating, &record);
    let store = TaskStore::new(board.root.join("state"));
    let (state, host) = (&mut board.state, &mut board.host);
    record_interrupted(&store, state, id, HostKind::Herdr, host).expect("recorded");
    board.clean(id);
    assert_eq!(board.panes(), ["w1:p1"]);
    assert!(!worktree.exists());
}

/// Its own workspace stayed open for another task, and Herdr opens the new checkout in that one.
#[test]
fn a_cleaned_task_never_launches_into_the_pane_that_kept_its_workspace() {
    let (mut board, id, record) = Board::dispatched("reused", "tab");
    board.pane("w2:p1", "w2", AGENT, Path::new(&record.worktree), AGENT);
    let other = "t9-implementer";
    board.pane("w2:p2", "w2", other, Path::new("/elsewhere"), other);
    board.clean(id);
    assert_eq!(board.panes(), ["w1:p1", "w2:p2"]);
    let record = board.dispatch(id, true).expect("relaunch");
    let changes = board.changes();
    assert!(
        !changes.iter().any(|call| call.contains("pane run w2:p2")),
        "{changes:?}"
    );
    let pane = record.session.strip_prefix("w2/").expect("a pane there");
    board.pane(pane, "w2", AGENT, Path::new(&record.worktree), AGENT);
    board.clean(id);
    assert_eq!(board.panes(), ["w1:p1", "w2:p2"]);

    // One that fails on the way takes nothing of the other task along.
    board.fails("pane-run", true);
    board.dispatch(id, true).expect_err("no launch");
    assert_eq!(board.panes(), ["w1:p1", "w2:p2"]);
    assert!(board.root.join("spaces/w2").exists());
}

/// The record names the place of the last launch by then, and not the workspace that stayed open.
#[test]
fn a_cleaned_task_never_launches_into_a_workspace_from_before_its_last_launch() {
    let (mut board, id, record) = Board::dispatched("reused-later", "tab");
    board.pane("w2:p1", "w2", AGENT, Path::new(&record.worktree), AGENT);
    let other = "t9-implementer";
    board.pane("w2:p2", "w2", other, Path::new("/elsewhere"), other);
    board.clean(id);
    board.profiles = placing("split");
    let record = board.dispatch(id, true).expect("split");
    let pane = record.session.strip_prefix("w1/").expect("beside tsk");
    board.runs(pane, AGENT, &record);
    board.clean(id);
    assert_eq!(board.panes(), ["w1:p1", "w2:p2"]);

    board.profiles = placing("tab");
    let record = board.dispatch(id, true).expect("relaunch");
    let changes = board.changes();
    assert!(
        !changes.iter().any(|call| call.contains("pane run w2:p2")),
        "{changes:?}"
    );
    let pane = record.session.strip_prefix("w2/").expect("a pane there");
    board.pane(pane, "w2", AGENT, Path::new(&record.worktree), AGENT);
    board.clean(id);
    assert_eq!(board.panes(), ["w1:p1", "w2:p2"]);
    assert!(board.root.join("spaces/w2").exists());
}

/// Herdr may open the checkout in a workspace that another task's agent is in, so an unknown stops it.
#[test]
fn nothing_launches_while_herdr_does_not_say_what_is_open() {
    let mut board = Board::new("unknown", "tab");
    let id = board.task("one");
    board.fails("pane-list", true);
    board.dispatch(id, false).expect_err("no launch");
    assert_eq!(board.changes(), Vec::<String>::new());
    board.fails("pane-list", false);
    board.dispatch(id, false).expect("launch");

    // A cleaned task alike.
    let (mut board, id, record) = Board::dispatched("reused-unknown", "split");
    board.clean(id);
    board.profiles = placing("tab");
    board.fails("pane-list", true);
    board.dispatch(id, true).expect_err("no launch");
    assert_eq!(board.changes(), Vec::<String>::new());
    assert!(!Path::new(&record.worktree).exists());
    board.fails("pane-list", false);
    board.dispatch(id, true).expect("relaunch");
}

/// The workspace `w9` was open on the worktree before, with a pane that nothing says whose it is.
fn open_in_w9(board: &Board, worktree: &str) {
    fs::write(board.root.join("spaces/w9"), format!("{worktree}\n")).expect("workspace");
    board.pane("w9:p1", "w9", "", Path::new("/elsewhere"), "unnamed");
}

/// The agent opens beside the pane of `w9`, and one that fails takes only itself back.
fn opens_beside_w9(board: &mut Board, id: Uuid, again: bool) {
    board.fails("pane-run", true);
    board.dispatch(id, again).expect_err("no launch");
    assert_eq!(board.panes(), ["w1:p1", "w9:p1"]);
    assert!(board.root.join("spaces/w9").exists());
    board.fails("pane-run", false);
    let record = board.dispatch(id, again).expect("launch");
    let changes = board.changes();
    assert!(
        !changes.iter().any(|call| call.contains("pane run w9:p1")),
        "{changes:?}"
    );
    let pane = record.session.strip_prefix("w9/").expect("a pane there");
    assert!(changes.iter().any(|call| call.contains(pane)));
    board.pane(pane, "w9", AGENT, Path::new(&record.worktree), AGENT);
    board.clean(id);
    assert_eq!(board.panes(), ["w1:p1", "w9:p1"]);
    assert!(board.root.join("spaces/w9").exists());
    assert!(!Path::new(&record.worktree).exists());
}

#[test]
fn a_kept_worktree_that_is_open_already_gets_a_pane_of_its_own() {
    let (mut board, id, record) = Board::dispatched("kept-open", "split");
    fs::remove_file(board.root.join("panes/w1:p2")).expect("pane");
    open_in_w9(&board, &record.worktree);
    board.profiles = placing("tab");
    opens_beside_w9(&mut board, id, true);
}

#[test]
fn a_first_launch_never_types_into_a_workspace_that_was_open_already() {
    let (mut board, id, record) = Board::dispatched("first", "split");
    board.clean(id);
    let id = board.forget_dispatch();
    open_in_w9(&board, &record.worktree);
    board.profiles = placing("tab");
    opens_beside_w9(&mut board, id, false);
}

#[test]
fn an_interrupted_launch_that_got_an_open_workspace_goes_on_beside_what_is_there() {
    let (mut board, _, mut record) = Board::dispatched("interrupted-open", "split");
    fs::remove_file(board.root.join("panes/w1:p2")).expect("pane");
    open_in_w9(&board, &record.worktree);
    record.session = String::new();
    let id = board.forget_dispatch();
    board.profiles = placing("tab");
    let before = Some(vec!["w1:p1".to_string(), "w9:p1".to_string()]);
    board.interrupted_with(id, LaunchStage::Creating, &record, false, before);
    let launched = board.dispatch(id, false).expect("launch");
    let changes = board.changes();
    assert!(
        !changes.iter().any(|call| call.contains("pane run w9:p1")),
        "{changes:?}"
    );
    assert!(launched.session.starts_with("w9/"), "{launched:?}");
}

/// Its root pane was not open before that launch, so it is the one that waits for the agent.
#[test]
fn an_interrupted_launch_goes_on_in_the_workspace_that_it_opened() {
    let (mut board, _, mut record) = Board::dispatched("interrupted-own", "tab");
    record.session = String::new();
    let id = board.forget_dispatch();
    let before = Some(vec!["w1:p1".to_string()]);
    board.interrupted_with(id, LaunchStage::Creating, &record, false, before);
    let launched = board.dispatch(id, false).expect("launch");
    assert_eq!(launched.session, "w2");
    let changes = board.changes();
    assert!(
        changes.iter().any(|call| call.contains("pane run w2:p1")),
        "{changes:?}"
    );
    assert_eq!(board.panes(), ["w1:p1", "w2:p1"]);
}

/// The note of a launch says what was open, or whoever picks it up could not tell.
#[test]
fn a_launch_notes_the_panes_from_before_it() {
    let mut board = Board::new("noted", "tab");
    let id = board.task("one");
    board.fails("worktree-create", true);
    board.dispatch(id, false).expect_err("no worktree");
    let noted = board.root.join("noted");
    let script = format!(
        "#!/bin/sh\ncat {0}/state/launching/* > {0}/noted\nexec {0}/herdr-real \"$@\"\n",
        board.root.display()
    );
    fs::rename(board.root.join("herdr"), board.root.join("herdr-real")).expect("stub");
    crate::test_stub::write_stub(&board.root.join("herdr"), &script, 0o755);
    board.dispatch(id, false).expect_err("no worktree");
    let noted = fs::read_to_string(noted).expect("note");
    assert!(noted.contains("w1:p1"), "{noted}");
}

/// Herdr gives the ids of what was closed to what is new, so they alone do not say that it was there.
#[test]
fn a_new_workspace_with_the_id_of_a_closed_one_is_the_agents_own() {
    let (mut board, id, _) = Board::dispatched("same-id", "tab");
    board.clean(id);
    fs::remove_file(board.root.join("panes/w2:p1")).expect("pane");
    fs::write(board.root.join("count"), "1").expect("count");
    let record = board.dispatch(id, true).expect("relaunch");
    assert_eq!(record.session, "w2");
    let changes = board.changes();
    assert!(
        changes.iter().any(|call| call.contains("pane run w2:p1")),
        "{changes:?}"
    );
}

#[test]
fn an_interrupted_split_is_found_in_the_workspace_that_the_pane_of_tsk_moved_to() {
    let (mut board, _, mut record) = Board::dispatched("moved-unnoted", "split");
    let worktree = PathBuf::from(&record.worktree);
    fs::write(board.root.join("spaces/w5"), "").expect("workspace");
    board.pane("w1:p1", "w5", "tsk", &board.project, "");
    board.pane("w1:p2", "w5", AGENT, &worktree, "");
    record.session = String::new();
    let id = board.forget_dispatch();
    board.interrupted(id, LaunchStage::Creating, &record);
    let store = TaskStore::new(board.root.join("state"));
    let (state, host) = (&mut board.state, &mut board.host);
    record_interrupted(&store, state, id, HostKind::Herdr, host).expect("recorded");
    board.clean(id);
    assert_eq!(board.panes(), ["w1:p1"]);
}

#[test]
fn a_split_from_a_pane_that_moved_is_recorded_where_it_opened() {
    let mut board = Board::new("moved-board", "split");
    fs::write(board.root.join("spaces/w5"), "").expect("workspace");
    board.pane("w1:p1", "w5", "tsk", &board.project, "");
    let id = board.task("one");
    let record = board.dispatch(id, false).expect("dispatch");
    assert_eq!(record.session, "w5/w1:p2");
    board.pane("w1:p2", "w5", AGENT, Path::new(&record.worktree), AGENT);
    assert!(matches!(board.check(id), AgentCheck::Running { .. }));
    board.clean(id);
    assert_eq!(board.panes(), ["w1:p1"]);
}

#[test]
fn another_boards_task_of_the_same_number_keeps_its_pane() {
    // In the workspace of this one.
    let (mut board, id, record) = Board::dispatched("same-number", "tab");
    board.pane("w2:p1", "w2", AGENT, Path::new(&record.worktree), AGENT);
    board.pane("w2:p2", "w2", AGENT, Path::new("/elsewhere"), "");
    board.clean(id);
    assert_eq!(board.panes(), ["w1:p1", "w2:p2"]);
    assert!(board.root.join("spaces/w2").exists());

    // Under the id that this one's pane had.
    let (mut board, id, _) = Board::dispatched("same-number-id", "split");
    board.pane("w1:p2", "w1", AGENT, Path::new("/elsewhere"), AGENT);
    assert!(board.is_gone(id));
    board.clean(id);
    assert_eq!(board.panes(), ["w1:p1", "w1:p2"]);
}

#[test]
fn a_last_pane_that_herdr_will_not_close_says_what_to_do() {
    let (mut board, id, record) = Board::dispatched("last", "split");
    fs::remove_file(board.root.join("panes/w1:p1")).expect("pane");
    board.fails("pane-close", true);
    let (state, host) = (&mut board.state, &mut board.host);
    let error = clean_with_host(state, id, HostKind::Herdr, host).expect_err("refused");
    let error = error.to_string();
    assert!(
        error.contains("it is the last pane of herdr workspace w1"),
        "{error}"
    );
    assert!(Path::new(&record.worktree).exists());
}

/// The label that said whose it is went, and the board still knows.
#[test]
fn a_renamed_pane_of_another_task_does_not_hide_that_the_agent_left() {
    let (mut board, id, _) = Board::dispatched("hidden", "tab");
    let (_, second) = board.split_in_w2();
    let pane = second
        .session
        .strip_prefix("w2/")
        .expect("in w2")
        .to_string();
    board.pane(
        &pane,
        "w2",
        "notes",
        Path::new(&second.worktree),
        "t2-implementer",
    );
    fs::remove_file(board.root.join("panes/w2:p1")).expect("pane");
    assert!(board.is_gone(id));
}

#[test]
fn each_split_of_a_marked_set_opens_beside_the_one_before() {
    let mut board = Board::new("set", "split");
    let ids = ["one", "two", "three"].map(|title| board.task(title));
    let jobs = ids.map(|id| {
        check_task(&board.state, id, &board.profiles, HostKind::Herdr).expect("eligible")
    });
    let batch = board.host.begin_launches(jobs.into());
    let deadline = Instant::now() + Duration::from_secs(60);
    while !batch.all_landed() {
        assert!(Instant::now() < deadline, "never landed");
        std::thread::sleep(Duration::from_millis(5));
    }
    for (_, outcome) in batch.take_landed() {
        outcome.expect("launched").claim.clear();
    }
    let anchors: Vec<_> = board
        .changes()
        .iter()
        .filter_map(|call| call.strip_prefix("pane split ")?.split(' ').next())
        .map(str::to_string)
        .collect();
    assert_eq!(anchors, ["w1:p1", "w1:p2", "w1:p3"]);
}
