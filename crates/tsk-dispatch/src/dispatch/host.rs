//! The terminal host tsk dispatches into, and the host-specific calls that are not git's.
//!
//! [`HostKind`] is detected once per invocation and passed by value wherever dispatch,
//! cleanup, or a start needs to know whether a host can answer. Each host-specific call below
//! matches on the kind, so a host adds an arm here instead of a flag through every caller.
//!
//! Rex dispatches without a host worktree feature: tsk runs `git worktree add` itself and opens
//! one Rex tab per task, in the session tsk runs in, whose only block runs the launcher as its
//! command. Cleanup closes that tab (never the session) and removes the worktree with git, only when `git worktree list` registers it
//! at the recorded path and the path follows tsk's own rule for the task's branch.

use std::path::{Path, PathBuf};
use std::process::Command;
use std::time::Duration;

use crate::domain::{AgentHost, Dispatch};

use serde_json::Value;

use super::herdr_pane::{self, HerdrHere};
use super::naming::Rename;
use super::system::git::{canonical_cleanup_path, same_path};
use super::system::herdr::{
    herdr_checkout_path, herdr_json, herdr_refused_with, AGENT_NOT_FOUND, WORKSPACE_NOT_FOUND,
};
use super::AgentNaming;

/// Which terminal host this invocation runs inside.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum HostKind {
    /// Inside Herdr (`HERDR_ENV=1`): dispatch can open workspaces and launch agents.
    Herdr,
    /// Inside a Rex terminal (`REX_BLOCK` or `REX_SESSION` set, outside Herdr): dispatch opens
    /// a tab in the session that terminal is in.
    Rex,
    /// No host: dispatch refuses, a start is a plain status change, cleanup leaves
    /// workspaces alone.
    Standalone,
}

impl HostKind {
    /// The host of this process, from its environment. The one place tsk reads `HERDR_ENV`,
    /// `REX_BLOCK`, and `REX_SESSION`. Environment only: the board asks on every loop.
    pub fn detect() -> Self {
        Self::from_env(
            std::env::var("HERDR_ENV").ok().as_deref(),
            std::env::var("REX_BLOCK").ok().as_deref(),
            std::env::var("REX_SESSION").ok().as_deref(),
        )
    }

    /// Where in Rex this process runs (`REX_BLOCK`, `REX_SESSION`), which decides the session a
    /// Rex dispatch opens its tab in. Blank values count as unset.
    pub fn rex_here() -> super::rex::RexHere {
        super::rex::RexHere {
            block: env_var("REX_BLOCK"),
            session: env_var("REX_SESSION"),
        }
    }

    /// The Herdr workspace and pane this process runs in (`HERDR_WORKSPACE_ID`, `HERDR_PANE_ID`),
    /// which a diff and a split agent open beside.
    pub fn herdr_here() -> HerdrHere {
        HerdrHere {
            workspace: env_var("HERDR_WORKSPACE_ID"),
            pane: env_var("HERDR_PANE_ID"),
        }
    }

    /// The host named by `HERDR_ENV`, `REX_BLOCK`, and `REX_SESSION`. Rex 1.0.1 sets `REX_BLOCK`
    /// and no `REX_SESSION` in the terminals it opens; tsk reads either; `REX_SERVER` and
    /// `REX_BIN_DIR` can be exported from a profile, so they say nothing about this terminal.
    /// Herdr wins when both are set: Herdr running in a Rex tab passes `REX_*` down to its
    /// panes, and the innermost multiplexer owns the pane.
    pub fn from_env(
        herdr_env: Option<&str>,
        rex_block: Option<&str>,
        rex_session: Option<&str>,
    ) -> Self {
        let set = |value: Option<&str>| value.is_some_and(|value| !value.trim().is_empty());
        if herdr_env == Some("1") {
            Self::Herdr
        } else if set(rex_block) || set(rex_session) {
            Self::Rex
        } else {
            Self::Standalone
        }
    }

    /// Whether a host can answer: open workspaces, launch agents, report them.
    pub fn is_hosted(self) -> bool {
        self != Self::Standalone
    }

    /// The host a dispatch from here records, `None` outside any host.
    pub fn agent_host(self) -> Option<AgentHost> {
        match self {
            Self::Herdr => Some(AgentHost::Herdr),
            Self::Rex => Some(AgentHost::Rex),
            Self::Standalone => None,
        }
    }

    /// Inside `host`.
    pub fn of(host: AgentHost) -> Self {
        match host {
            AgentHost::Herdr => Self::Herdr,
            AgentHost::Rex => Self::Rex,
        }
    }

    /// The host that answers for the dispatch `record`: this one, or on another machine always
    /// the one the dispatch runs in, whatever this process runs inside.
    pub fn for_record(self, record: &Dispatch) -> Self {
        match &record.env {
            Some(_) => Self::of(record.host),
            None => self,
        }
    }

    /// Whether the workspace of `record` is still open on `worktree`, a checkout already
    /// deleted. No host: never open.
    ///
    /// Cleanup refuses a record another host owns before asking, so each arm sees only its own
    /// host's records.
    ///
    /// Rex tabs never change checkout, so the recorded tab is open while Rex lists it.
    /// A Rex that cannot answer leaves it open, for the close to fail and say why. `cli` is this
    /// host's own command.
    pub(super) fn workspace_open_on(self, cli: &Path, record: &Dispatch, worktree: &Path) -> bool {
        match self {
            Self::Herdr if !herdr_pane::names_pane(&record.session) => {
                herdr_workspace_open_on(cli, &record.session, worktree)
            }
            Self::Herdr | Self::Rex => self.dispatch_open(cli, record, worktree).unwrap_or(true),
            Self::Standalone => false,
        }
    }

    /// Refuse a relaunch into the workspace `workspace_id` while it is open on another checkout
    /// than `worktree`. One that is closed gets a new workspace.
    ///
    /// Rex tabs name no checkout. A relaunch there opens its block in `worktree`, or types into a
    /// shell it finds in it. A pane in a shared Herdr workspace is found by its agent and worktree.
    pub(super) fn confirm_workspace(
        self,
        herdr: &Path,
        workspace_id: &str,
        worktree: &Path,
    ) -> Result<(), String> {
        if self != Self::Herdr || herdr_pane::names_pane(workspace_id) {
            return Ok(());
        }
        match herdr_workspace_checkout(herdr, workspace_id)? {
            Some(Some(open)) if same_path(&open, worktree) => Ok(()),
            None => Ok(()),
            Some(_) => Err(format!(
                "workspace {workspace_id} is not open on {}; close it to relaunch",
                worktree.display()
            )),
        }
    }

    /// Whether the workspace of `record` is open on one of `project`'s worktrees, and if so
    /// whether that checkout is `worktree`: `(exists, matches)`. No host: `(false, true)`.
    ///
    /// Rex knows no worktrees: the tab is looked up by its recorded id, and `worktree`
    /// (already registered with git at the recorded path) must sit where tsk puts a checkout of
    /// its branch, `<root>/<repo>/<directory>`, whether or not the session is still open. So it is for
    /// an agent in one pane of a Herdr workspace, whose worktree git made.
    pub(super) fn worktree_workspace(
        self,
        cli: &Path,
        project: &Path,
        record: &Dispatch,
        worktree: &Path,
    ) -> Result<(bool, bool), String> {
        match self {
            Self::Herdr if !herdr_pane::names_pane(&record.session) => {
                herdr_worktree_workspace(cli, project, &record.session, worktree)
            }
            Self::Herdr | Self::Rex => Ok((
                self.dispatch_open(cli, record, worktree)?,
                follows_path_rule(project, &record.branch, worktree),
            )),
            Self::Standalone => Ok((false, true)),
        }
    }

    /// Whether a dispatch whose worktree git made still has its tab or pane, or a reviewer's, open: for
    /// the task that the branch of `record` names.
    fn dispatch_open(self, cli: &Path, record: &Dispatch, worktree: &Path) -> Result<bool, String> {
        let number = super::naming::task_of_branch(&record.branch);
        match self {
            Self::Rex => super::rex::dispatch_open(cli, &record.session, number, worktree),
            Self::Herdr => herdr_pane::is_open(cli, &record.session, number, worktree),
            Self::Standalone => Ok(false),
        }
    }

    /// Label the pane of the agent just named `naming.name` with that name (Herdr only: the
    /// label outlives a server restart that clears the name). Rex labels its block at launch.
    pub(super) fn label_named_pane(self, naming: &AgentNaming) -> Result<(), String> {
        match self {
            Self::Herdr => super::system::herdr::herdr_label_pane(
                &naming.pane_id,
                &naming.name,
                super::system::herdr::HERDR_LABEL_TIMEOUT,
            ),
            Self::Rex | Self::Standalone => Ok(()),
        }
    }

    /// One attempt to give the agent in `naming.pane_id` its name, bounded by `left`.
    pub(super) fn rename_agent(self, naming: &AgentNaming, left: Duration) -> Rename {
        match self {
            Self::Herdr => herdr_rename_agent(naming, left),
            // The Rex block is labelled when the tab opens; nothing to wait for.
            Self::Rex => Rename::Final(Ok(())),
            Self::Standalone => Rename::Final(Err("no host to name the agent in".into())),
        }
    }
}

/// Whether `worktree` is where dispatch checks out `branch` of `project`: a folder named for
/// the branch ([`herdr_worktree_directory`]) inside one named for the repository, under any
/// root (the configured root may have moved since).
pub(super) fn follows_path_rule(project: &Path, branch: &str, worktree: &Path) -> bool {
    follows_path_rule_on(project, branch, worktree, cfg!(windows))
}

fn follows_path_rule_on(project: &Path, branch: &str, worktree: &Path, windows: bool) -> bool {
    let directory = herdr_worktree_directory(branch);
    let same = |a: Option<&std::ffi::OsStr>, b: Option<&std::ffi::OsStr>| match (a, b) {
        (Some(a), Some(b)) if windows => {
            a.to_string_lossy().to_lowercase() == b.to_string_lossy().to_lowercase()
        }
        (Some(a), Some(b)) => a == b,
        _ => false,
    };
    let repo = worktree.parent().and_then(Path::file_name);
    !directory.is_empty()
        && same(worktree.file_name(), Some(std::ffi::OsStr::new(&directory)))
        && same(repo, project.file_name())
}

/// The environment variable `name`. A blank value counts as unset.
fn env_var(name: &str) -> Option<String> {
    let value = std::env::var(name).ok();
    value.filter(|value| !value.trim().is_empty())
}

/// Whether the recorded workspace is still open on `worktree`, a checkout already deleted.
/// Herdr keeps a workspace's checkout path after the directory goes (and after a `git
/// worktree prune`), so only a workspace that still names this checkout reads as open: an id
/// that now names another checkout, or none, is never closed. A Herdr that cannot answer
/// leaves it open, for the close to fail and say why.
fn herdr_workspace_open_on(herdr: &Path, workspace_id: &str, worktree: &Path) -> bool {
    match herdr_workspace_checkout(herdr, workspace_id) {
        Ok(Some(open)) => open.is_some_and(|open| same_path(&open, worktree)),
        Ok(None) => false,
        Err(_) => true,
    }
}

/// The checkout the workspace `workspace_id` names, if it names one. `None` when Herdr has no such
/// workspace.
fn herdr_workspace_checkout(
    herdr: &Path,
    workspace_id: &str,
) -> Result<Option<Option<PathBuf>>, String> {
    let output = crate::process::output(
        Command::new(herdr).args(["workspace", "get", workspace_id]),
        "herdr",
        super::HERDR_CALL_TIMEOUT,
    )?;
    if herdr_refused_with(&output, WORKSPACE_NOT_FOUND) {
        return Ok(None);
    }
    if !output.status.success() {
        return Err(herdr_json(output).expect_err("a failed call"));
    }
    let value = serde_json::from_slice::<Value>(&output.stdout).unwrap_or(Value::Null);
    Ok(Some(
        value
            .pointer("/result/workspace/worktree")
            .and_then(herdr_checkout_path)
            .and_then(|path| canonical_cleanup_path(Path::new(path)).ok()),
    ))
}

fn herdr_worktree_workspace(
    herdr: &Path,
    project: &Path,
    workspace_id: &str,
    worktree: &Path,
) -> Result<(bool, bool), String> {
    // Herdr refuses `worktree list` outside a Git work tree, whatever `--cwd` says.
    let listed = crate::process::output(
        Command::new(herdr)
            .args(["worktree", "list", "--cwd"])
            .arg(project)
            .current_dir(project),
        "herdr",
        super::HERDR_CALL_TIMEOUT,
    )?;
    let value = herdr_json(listed)?;
    let workspace = value
        .pointer("/result/worktrees")
        .and_then(Value::as_array)
        .and_then(|worktrees| {
            worktrees.iter().find(|entry| {
                entry.get("open_workspace_id").and_then(Value::as_str) == Some(workspace_id)
            })
        });
    Ok(match workspace {
        Some(entry) => {
            let matches = herdr_checkout_path(entry)
                .and_then(|path| canonical_cleanup_path(Path::new(path)).ok())
                .is_some_and(|path| same_path(&path, worktree));
            (true, matches)
        }
        None => (false, true),
    })
}

fn herdr_rename_agent(naming: &AgentNaming, left: Duration) -> Rename {
    let mut rename = Command::new("herdr");
    rename.args(["agent", "rename", &naming.pane_id, &naming.name]);
    let output = match crate::git_base::bounded_process_output(rename, "herdr", left) {
        Ok(output) => output,
        Err(error) => return Rename::Final(Err(error)),
    };
    let undetected = herdr_refused_with(&output, AGENT_NOT_FOUND);
    let result = herdr_json(output).map(|_| ());
    match result {
        Err(error) if undetected => Rename::Undetected(error),
        result => Rename::Final(result),
    }
}

/// Where dispatch checks out a new worktree for `branch`, on any host:
/// `<root>/<repo>/<directory>`. `None` when `project` has no name.
pub(super) fn worktree_path(root: &Path, project: &Path, branch: &str) -> Option<PathBuf> {
    project
        .file_name()
        .map(|repo| root.join(repo).join(herdr_worktree_directory(branch)))
}

/// The root new worktrees of `project` go under: `[project."<path>"] worktrees`, then
/// `[dispatch] worktrees`, or `<state_dir>/worktrees`, made absolute. A root that puts
/// checkouts (`<root>/<repo>/…`) inside the project refuses: the checkout would sit in the
/// tree it was cut from.
#[cfg(test)]
pub(super) fn worktree_root(state_dir: &Path, project: &Path) -> Result<PathBuf, String> {
    worktree_root_with_source(state_dir, project).map(|(root, _)| root)
}

/// Like [`worktree_root`], also returning which `config.toml` table (or the default) supplied
/// the root.
pub(super) fn worktree_root_with_source(
    state_dir: &Path,
    project: &Path,
) -> Result<(PathBuf, crate::agents::WorktreeSource), String> {
    let settings =
        crate::agents::DispatchSettings::load(state_dir).map_err(|error| error.to_string())?;
    worktree_root_with_settings(state_dir, project, &settings)
}

/// Like [`worktree_root_with_source`], resolving from an already-loaded `DispatchSettings`
/// snapshot without re-reading `config.toml`.
pub(super) fn worktree_root_with_settings(
    state_dir: &Path,
    project: &Path,
    settings: &crate::agents::DispatchSettings,
) -> Result<(PathBuf, crate::agents::WorktreeSource), String> {
    use crate::agents::WorktreeSource;
    let (configured, source) = settings.worktrees_for(project);
    let root = configured
        .map(Path::to_path_buf)
        .unwrap_or_else(|| state_dir.join("worktrees"));
    let root = std::path::absolute(&root)
        .map_err(|error| format!("could not resolve {}: {error}", root.display()))?;
    // Checkouts land in `<root>/<repo>`, so that folder is what must stay outside.
    let checkouts = project
        .file_name()
        .map_or_else(|| root.clone(), |repo| root.join(repo));
    let candidates = [lexical(&checkouts), resolve_existing_prefix(&checkouts)];
    let projects = [lexical(project), resolve_existing_prefix(project)];
    let inside = candidates.iter().any(|checkouts| {
        projects
            .iter()
            .any(|project| path_within(checkouts, project))
    });
    if inside {
        let suggestion = project
            .file_name()
            .map(|repo| format!(", such as {}-worktrees", repo.to_string_lossy()))
            .unwrap_or_default();
        let message = match source {
            WorktreeSource::Project => format!(
                "config.toml: [project] worktrees {} puts checkouts at {}, inside the project {}; pick a folder outside it{suggestion}",
                root.display(),
                checkouts.display(),
                project.display()
            ),
            WorktreeSource::Dispatch => format!(
                "config.toml: [dispatch] worktrees {} puts checkouts at {}, inside the project {}; pick a folder outside it{suggestion}",
                root.display(),
                checkouts.display(),
                project.display()
            ),
            WorktreeSource::Default => format!(
                "state directory worktrees {} puts checkouts at {}, inside the project {}; set [dispatch] or [project] worktrees outside it{suggestion}",
                root.display(),
                checkouts.display(),
                project.display()
            ),
        };
        return Err(message);
    }
    Ok((root, source))
}

/// `path` with its longest existing ancestor canonicalized, so symlinks resolve before a
/// containment check; the rest is appended, then `.` and `..` fold away lexically.
fn resolve_existing_prefix(path: &Path) -> PathBuf {
    let mut rest = Vec::new();
    let mut current = path;
    loop {
        if let Ok(canonical) = current.canonicalize() {
            let joined = rest
                .iter()
                .rev()
                .fold(canonical, |acc, part: &&std::ffi::OsStr| acc.join(part));
            return lexical(&joined);
        }
        match (current.parent(), current.components().next_back()) {
            (Some(parent), Some(last)) => {
                rest.push(last.as_os_str());
                current = parent;
            }
            _ => return lexical(path),
        }
    }
}

/// `path` with `.` dropped and each `..` removing the folder before it, without touching
/// the disk. A `..` at the root stays at the root.
fn lexical(path: &Path) -> PathBuf {
    use std::path::Component;
    let mut out = PathBuf::new();
    for component in path.components() {
        match component {
            Component::CurDir => {}
            Component::ParentDir => {
                if matches!(out.components().next_back(), Some(Component::Normal(_))) {
                    out.pop();
                }
            }
            other => out.push(other.as_os_str()),
        }
    }
    out
}

/// Whether `path` is `ancestor` or below it. Windows compares without case.
fn path_within(path: &Path, ancestor: &Path) -> bool {
    if cfg!(windows) {
        let lower = |path: &Path| PathBuf::from(path.to_string_lossy().to_lowercase());
        lower(path).starts_with(lower(ancestor))
    } else {
        path.starts_with(ancestor)
    }
}

/// Directory a worktree for `branch` checks out in, on any host (Herdr's own rule): every run
/// of characters other than ASCII letters and digits becomes one `-`, so `tsk/t1-café-東京`
/// checks out in `tsk-t1-caf`.
pub(super) fn herdr_worktree_directory(branch: &str) -> String {
    branch
        .split(|character: char| !character.is_ascii_alphanumeric())
        .filter(|part| !part.is_empty())
        .collect::<Vec<_>>()
        .join("-")
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::fs;
    use std::sync::atomic::{AtomicUsize, Ordering};

    static SEQ: AtomicUsize = AtomicUsize::new(0);

    fn temp_root(name: &str) -> PathBuf {
        let root = std::env::temp_dir().join(format!(
            "tsk-host-{name}-{}-{}",
            std::process::id(),
            SEQ.fetch_add(1, Ordering::Relaxed)
        ));
        fs::create_dir_all(&root).expect("mkdir");
        root
    }

    #[test]
    fn worktrees_go_under_the_state_dir_unless_config_moves_them() {
        let root = temp_root("worktree-root");
        let (state, project) = (root.join("state"), root.join("app"));
        fs::create_dir_all(&state).expect("state");
        fs::create_dir_all(&project).expect("project");
        let default = worktree_root(&state, &project).expect("default root");
        assert_eq!(default, state.join("worktrees"));
        assert_eq!(
            worktree_path(&default, &project, "tsk/t12-fix-login-timeout"),
            Some(state.join("worktrees/app/tsk-t12-fix-login-timeout"))
        );
        assert!(!default.exists(), "resolving creates nothing");

        let elsewhere = root.join("elsewhere");
        let configure = |worktrees: &Path| {
            fs::write(
                state.join("config.toml"),
                format!("[dispatch]\nworktrees = '{}'\n", worktrees.display()),
            )
            .expect("config");
        };
        configure(&elsewhere);
        assert_eq!(worktree_root(&state, &project), Ok(elsewhere));

        // Inside the project refuses, also when reached through `..` or a symlink.
        for inside in [
            project.join("wt"),
            project.clone(),
            root.join("state/../app/wt"),
        ] {
            configure(&inside);
            let error = worktree_root(&state, &project).unwrap_err();
            assert!(error.contains("inside the project"), "{error}");
        }
        #[cfg(unix)]
        {
            std::os::unix::fs::symlink(&project, root.join("link")).expect("symlink");
            configure(&root.join("link/wt"));
            assert!(worktree_root(&state, &project).is_err());
        }
        // `..` after a folder that does not exist yet still resolves into the project.
        configure(&root.join("not-yet/../app/wt"));
        assert!(worktree_root(&state, &project).is_err());
        configure(&root.join("app/not-yet/../wt"));
        assert!(worktree_root(&state, &project).is_err());
        // The project's parent puts every checkout at `<parent>/<repo>`: the project itself.
        configure(&root);
        let error = worktree_root(&state, &project).unwrap_err();
        assert!(
            error.contains(&format!(
                "puts checkouts at {}, inside the project {}",
                project.display(),
                project.display()
            )) && error.contains("such as app-worktrees"),
            "{error}"
        );
        configure(&root.join("not-yet/.."));
        assert!(worktree_root(&state, &project).is_err());
        // A sibling whose name starts like the project's is outside it.
        configure(&root.join("app-worktrees"));
        assert!(worktree_root(&state, &project).is_ok());
        // A state dir inside the project puts its default root there too: refused.
        let nested = project.join(".tsk");
        fs::create_dir_all(&nested).expect("nested");
        let default_inside = worktree_root(&nested, &project).unwrap_err();
        assert!(
            default_inside.starts_with("state directory worktrees "),
            "{default_inside}"
        );

        fs::write(state.join("config.toml"), "[dispatch]\nworktrees = 'rel'\n").expect("config");
        let error = worktree_root(&state, &project).unwrap_err();
        assert!(error.starts_with("config.toml: [dispatch] "), "{error}");
        fs::remove_dir_all(root).expect("cleanup");
    }

    #[test]
    fn project_worktrees_override_dispatch_and_refuse_inside_project_with_source_prefix() {
        use crate::agents::WorktreeSource;
        let root = temp_root("project-worktree-root");
        let (state, project, other) = (root.join("state"), root.join("app"), root.join("other"));
        let (dispatch_wt, project_wt) = (root.join("dispatch-wt"), root.join("project-wt"));
        fs::create_dir_all(&state).expect("state");
        fs::create_dir_all(&project).expect("project");
        fs::create_dir_all(&other).expect("other");

        assert_eq!(
            worktree_root_with_source(&state, &project),
            Ok((state.join("worktrees"), WorktreeSource::Default))
        );

        fs::write(
            state.join("config.toml"),
            format!(
                "[dispatch]\nworktrees = '{}'\n[project.'{}']\nworktrees = '{}'\n",
                dispatch_wt.display(),
                project.display(),
                project_wt.display()
            ),
        )
        .expect("config");
        assert_eq!(
            worktree_root_with_source(&state, &project),
            Ok((project_wt, WorktreeSource::Project))
        );
        assert_eq!(
            worktree_root_with_source(&state, &other),
            Ok((dispatch_wt, WorktreeSource::Dispatch))
        );

        fs::write(
            state.join("config.toml"),
            format!(
                "[project.'{}']\nworktrees = '{}'\n",
                project.display(),
                project.join("wt").display()
            ),
        )
        .expect("config");
        let error = worktree_root(&state, &project).unwrap_err();
        assert!(
            error.starts_with("config.toml: [project] worktrees ")
                && error.contains("inside the project"),
            "{error}"
        );

        fs::write(
            state.join("config.toml"),
            format!("[project.'{}']\nworktrees = 'rel'\n", project.display()),
        )
        .expect("config");
        let error = worktree_root(&state, &project).unwrap_err();
        assert!(
            error.starts_with(&format!(
                "config.toml: project {:?}: worktrees ",
                project.display()
            )),
            "{error}"
        );
        fs::remove_dir_all(root).expect("cleanup");
    }

    #[test]
    fn a_relative_state_dir_gives_an_absolute_root() {
        let root =
            worktree_root(Path::new("relative-state"), Path::new("/nowhere/app")).expect("root");
        assert!(root.is_absolute(), "{}", root.display());
        assert!(root.ends_with("relative-state/worktrees"));
    }

    #[test]
    fn follows_path_rule_ignores_folder_casing_only_on_windows() {
        let project = Path::new("/repos/MyApp");
        let worktree = Path::new("/worktrees/myapp/TSK-T12-FIX");
        assert!(follows_path_rule_on(project, "tsk/t12-fix", worktree, true));
        assert!(!follows_path_rule_on(
            project,
            "tsk/t12-fix",
            worktree,
            false
        ));
    }
}
