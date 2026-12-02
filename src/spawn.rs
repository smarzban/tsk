//! `tsk spawn`: run a task's agent in a new terminal window, in the project folder itself.
//!
//! Unlike dispatch, a spawn needs no Herdr or Rex and makes no worktree or branch. It opens
//! the terminal `[spawn] terminal` names on the task's project folder and runs a profile's
//! command there through the same one-shot launcher dispatch uses. It writes nothing to the
//! board: the agent sets the task started itself, and tsk keeps no record of the window.

use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use uuid::Uuid;

use crate::agents::{
    unix_env_refusal, AgentProfiles, RenderContext, RenderedLaunch, SpawnSettings, SPAWN_PROMPT,
};
use crate::dispatch::{sh_launch_line, DispatchError, DispatchHost, SystemDispatchHost};
use crate::domain::{DomainState, TaskScope};

/// Why a spawn opened nothing.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum SpawnError {
    UnknownTask,
    SoftDeletedTask,
    /// A desk task has no project folder to open.
    DeskTask,
    /// The task's project folder is not on this machine.
    MissingProject(String),
    /// No `--agent`, no agent assigned, and no `[spawn] agent`.
    NoAgent,
    UnknownAgent(String),
    /// `[spawn] terminal` is not set.
    NoTerminal,
    /// `config.toml` is broken, or the profile's `env` cannot be exported.
    Config(String),
    UnsupportedPlatform,
    UnsafeStateDir(String),
    /// The launcher could not be written, or the terminal did not start.
    Terminal(String),
    Store(String),
}

impl SpawnError {
    pub fn code(&self) -> &'static str {
        match self {
            Self::UnknownTask => "unknown-task",
            Self::SoftDeletedTask => "soft-deleted-task",
            Self::DeskTask => "desk-task",
            Self::MissingProject(_) => "missing-project",
            Self::NoAgent => "no-agent",
            Self::UnknownAgent(_) => "unknown-agent",
            Self::NoTerminal => "no-terminal",
            Self::Config(_) => "agent-config",
            Self::UnsupportedPlatform => "unsupported-platform",
            Self::UnsafeStateDir(_) => "unsafe-state-dir",
            Self::Terminal(_) => "terminal-failed",
            Self::Store(_) => "store-error",
        }
    }
}

impl std::fmt::Display for SpawnError {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::UnknownTask => write!(formatter, "task is not on the board"),
            Self::SoftDeletedTask => write!(formatter, "deleted tasks cannot be spawned"),
            Self::DeskTask => write!(
                formatter,
                "a desk task has no project folder to open a terminal in"
            ),
            Self::MissingProject(path) => write!(formatter, "project folder {path} does not exist"),
            Self::NoAgent => write!(
                formatter,
                "no agent to run: assign one, pass --agent, or set [spawn] agent in config.toml"
            ),
            Self::UnknownAgent(name) => write!(formatter, "unknown agent {name}"),
            Self::NoTerminal => write!(
                formatter,
                "no terminal to open: set [spawn] terminal in config.toml"
            ),
            Self::UnsupportedPlatform => write!(formatter, "spawn is not supported on Windows"),
            Self::Config(reason)
            | Self::UnsafeStateDir(reason)
            | Self::Terminal(reason)
            | Self::Store(reason) => write!(formatter, "{reason}"),
        }
    }
}

impl std::error::Error for SpawnError {}

/// One spawn, fully rendered: what `--show-prompt` prints and [`run`] opens.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SpawnPlan {
    pub number: u64,
    /// The profile that runs.
    pub agent: String,
    /// The task's project folder, where the terminal opens.
    pub project: PathBuf,
    /// The terminal's command, placeholders filled; the launcher goes after it.
    pub terminal: Vec<String>,
    /// The agent's command, with the prompt as its last argument, and its `env`.
    pub launch: RenderedLaunch,
}

/// Decide what a spawn of `id` would open, without opening or writing anything. The agent is
/// `agent` when given, else the task's agent assignee, else `[spawn] agent`.
pub fn plan(
    state: &DomainState,
    id: Uuid,
    profiles: &AgentProfiles,
    settings: &SpawnSettings,
    agent: Option<&str>,
) -> Result<SpawnPlan, SpawnError> {
    let task = state.get(id).ok_or(SpawnError::UnknownTask)?;
    let number = task.number.ok_or(SpawnError::UnknownTask)?;
    if task.soft_deleted {
        return Err(SpawnError::SoftDeletedTask);
    }
    let TaskScope::Project { path } = &task.scope else {
        return Err(SpawnError::DeskTask);
    };
    let project = PathBuf::from(path);
    if !project.is_dir() {
        return Err(SpawnError::MissingProject(path.clone()));
    }
    let agent = agent
        .map(|name| name.trim().trim_start_matches('@'))
        .or(task.agent_assignee())
        .or(settings.agent.as_deref())
        .ok_or(SpawnError::NoAgent)?
        .to_string();
    let profile = profiles
        .get(&agent)
        .ok_or_else(|| SpawnError::UnknownAgent(agent.clone()))?;
    let terminal = settings.terminal.as_ref().ok_or(SpawnError::NoTerminal)?;

    // The branch checked out in the project folder, for a profile's own `{branch}`; empty
    // outside git or on a detached HEAD. Nothing is based on anything, so `{base}` is empty.
    let branch = crate::git_base::git_process_output(&project, &["branch", "--show-current"])
        .ok()
        .filter(|output| output.status.success())
        .map(|output| String::from_utf8_lossy(&output.stdout).trim().to_string())
        .unwrap_or_default();
    let steps = crate::dispatch::rendered_steps(task);
    let mut launch = profile.render_with(
        SPAWN_PROMPT,
        &RenderContext {
            number,
            title: &task.title,
            notes: task.notes.as_deref().unwrap_or_default(),
            steps: &steps,
            worktree: path,
            branch: &branch,
            base: "",
        },
        profiles.project(&project),
    );
    launch
        .env
        .insert(crate::domain::AGENT_ENV.to_string(), agent.clone());
    if let Some(refusal) = unix_env_refusal(&launch.env) {
        return Err(SpawnError::Config(refusal));
    }

    let number_text = number.to_string();
    let terminal = terminal
        .iter()
        .map(|word| {
            // The title goes in last: it is the one value that may hold a placeholder's text.
            word.replace("{dir}", path)
                .replace("{number}", &number_text)
                .replace("{agent}", &agent)
                .replace("{title}", &task.title)
        })
        .collect();
    Ok(SpawnPlan {
        number,
        agent,
        project,
        terminal,
        launch,
    })
}

/// [`plan`] for the task `matches` picks, from the store and `config.toml` in `state_dir`.
pub fn plan_in(
    state_dir: &Path,
    matches: impl Fn(&crate::domain::Task) -> bool,
    agent: Option<&str>,
) -> Result<SpawnPlan, SpawnError> {
    let state = crate::store::TaskStore::new(state_dir)
        .load()
        .map_err(|error| SpawnError::Store(error.to_string()))?;
    let id = state
        .tasks()
        .iter()
        .find(|task| matches(task))
        .map(|task| task.id)
        .ok_or(SpawnError::UnknownTask)?;
    plan_loaded(&state, id, state_dir, agent)
}

/// [`plan`] for a task of an already loaded board, with `config.toml` read from `state_dir`.
pub fn plan_loaded(
    state: &DomainState,
    id: Uuid,
    state_dir: &Path,
    agent: Option<&str>,
) -> Result<SpawnPlan, SpawnError> {
    let config = |error: crate::agents::AgentLoadError| SpawnError::Config(error.to_string());
    let profiles = AgentProfiles::load(state_dir).map_err(config)?;
    let settings = SpawnSettings::load(state_dir).map_err(config)?;
    plan(state, id, &profiles, &settings, agent)
}

/// Starts a terminal: its full command, and the folder to start it in.
pub type OpenTerminal<'a> = dyn FnMut(&[String], &Path) -> Result<(), String> + 'a;

/// Write the plan's launcher under `state_dir` and hand `open` the terminal's full command
/// and the folder to start it in. A refused open leaves no launcher behind.
pub fn run(
    plan: &SpawnPlan,
    state_dir: &Path,
    open: &mut OpenTerminal<'_>,
) -> Result<(), SpawnError> {
    if cfg!(windows) {
        return Err(SpawnError::UnsupportedPlatform);
    }
    let mut host = SystemDispatchHost::in_state_dir(state_dir);
    // Two spawns of one task never share a launcher: each deletes its own once it runs.
    let stamp = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_or(0, |since| since.as_nanos());
    let id = format!("spawn-t{}-{}-{stamp:x}", plan.number, std::process::id());
    let launcher = host.launcher_path(&id).map_err(SpawnError::Terminal)?;
    // The launcher re-runs itself by path through the login shell, like a dispatch's.
    sh_launch_line(&launcher).map_err(|error| match error {
        DispatchError::UnsafeStateDir(reason) => SpawnError::UnsafeStateDir(reason),
        other => SpawnError::Terminal(other.to_string()),
    })?;
    host.write_launcher(&id, &plan.launch.shell_script(&launcher.to_string_lossy()))
        .map_err(SpawnError::Terminal)?;
    let mut argv = plan.terminal.clone();
    argv.push("/bin/sh".into());
    argv.push(launcher.to_string_lossy().into_owned());
    open(&argv, &plan.project).map_err(|reason| {
        host.remove_launcher(&id);
        SpawnError::Terminal(reason)
    })
}

/// How long a terminal gets to refuse its arguments before the spawn counts as opened.
const REFUSAL_WINDOW: Duration = Duration::from_millis(250);

/// Start the terminal `argv` in `dir`, detached from this process: its own process group and
/// no stdio, so it outlives the board and never draws over it. A terminal that exits with a
/// failure straight away (a missing program, a flag it does not know) is an error; one that
/// exits cleanly handed the window to a running instance.
pub fn open_terminal(argv: &[String], dir: &Path) -> Result<(), String> {
    let (program, arguments) = argv.split_first().ok_or("the terminal command is empty")?;
    let mut command = Command::new(program);
    command
        .args(arguments)
        .current_dir(dir)
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null());
    #[cfg(unix)]
    std::os::unix::process::CommandExt::process_group(&mut command, 0);
    let mut child = command
        .spawn()
        .map_err(|error| format!("could not run {program}: {error}"))?;
    std::thread::sleep(REFUSAL_WINDOW);
    match child.try_wait() {
        Ok(Some(status)) if !status.success() => Err(format!("{program} exited with {status}")),
        Ok(Some(_)) => Ok(()),
        // Still open: reap it whenever it closes, so a long-lived board keeps no zombie.
        _ => {
            std::thread::spawn(move || drop(child.wait()));
            Ok(())
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::domain::{Assignee, ProvenanceOrigin};
    use std::sync::atomic::{AtomicU64, Ordering};

    static NEXT: AtomicU64 = AtomicU64::new(0);

    fn temp_dir(label: &str) -> PathBuf {
        let dir = std::env::temp_dir().join(format!(
            "tsk-spawn-{label}-{}-{}",
            std::process::id(),
            NEXT.fetch_add(1, Ordering::Relaxed)
        ));
        std::fs::create_dir_all(&dir).expect("temp dir");
        dir
    }

    /// A state dir holding `config`, and a board with one task in `project`.
    fn board(config: &str, project: Option<&Path>) -> (PathBuf, DomainState, Uuid) {
        let state_dir = temp_dir("state");
        std::fs::write(state_dir.join("config.toml"), config).expect("config");
        let mut state = DomainState::new();
        let scope = match project {
            Some(project) => TaskScope::Project {
                path: project.to_string_lossy().into_owned(),
            },
            None => TaskScope::Global,
        };
        let id = state
            .create(
                "Fix {dir} login",
                None,
                scope,
                ProvenanceOrigin::Manual,
                None,
            )
            .expect("task added");
        state.assign_numbers_for_persistence();
        (state_dir, state, id)
    }

    const CONFIG: &str = "[agent.omp]\ncommand = [\"omp\", \"--cwd\", \"{worktree}\"]\n\n\
        [agent.other]\ncommand = [\"other\"]\nprompt = \"T{number} on {branch}\"\n\n\
        [spawn]\nterminal = [\"term\", \"--dir={dir}\", \"--title=T{number} {title} @{agent}\", \"-e\"]\n\
        agent = \"omp\"\n";

    #[test]
    fn an_unassigned_task_runs_the_default_agent_in_the_project_folder() {
        let project = temp_dir("project");
        let (state_dir, state, id) = board(CONFIG, Some(&project));
        let plan = plan_loaded(&state, id, &state_dir, None).expect("plan");
        let dir = project.to_string_lossy().into_owned();

        assert_eq!(plan.agent, "omp");
        assert_eq!(plan.project, project);
        // The title's own `{dir}` is task text, never a placeholder.
        assert_eq!(
            plan.terminal,
            [
                "term".to_string(),
                format!("--dir={dir}"),
                "--title=T1 Fix {dir} login @omp".to_string(),
                "-e".to_string()
            ]
        );
        assert_eq!(plan.launch.argv[..3], ["omp", "--cwd", dir.as_str()]);
        let prompt = plan.launch.argv.last().expect("prompt");
        assert!(
            prompt.starts_with(&format!(
                "You were started on T1 (Fix {{dir}} login) in {dir},"
            )),
            "{prompt}"
        );
        assert!(prompt.contains("tsk status 1 started --no-dispatch"));
        assert!(!prompt.contains("pull request"), "no worktree workflow");
        assert_eq!(
            plan.launch.env.get(crate::domain::AGENT_ENV),
            Some(&"omp".to_string())
        );
    }

    #[test]
    fn the_agent_is_the_flag_then_the_assignee_then_the_default() {
        let project = temp_dir("project");
        let (state_dir, mut state, id) = board(CONFIG, Some(&project));
        state
            .assign(id, Some(Assignee::agent("other")))
            .expect("assigned");

        let assigned = plan_loaded(&state, id, &state_dir, None).expect("plan");
        assert_eq!(assigned.agent, "other");
        // A profile's own prompt replaces the spawn default; `{branch}` is empty outside git.
        assert_eq!(assigned.launch.argv, ["other", "T1 on "]);

        let flagged = plan_loaded(&state, id, &state_dir, Some("@omp")).expect("plan");
        assert_eq!(flagged.agent, "omp");

        assert_eq!(
            plan_loaded(&state, id, &state_dir, Some("nobody")),
            Err(SpawnError::UnknownAgent("nobody".into()))
        );
    }

    #[test]
    fn a_spawn_refuses_what_it_cannot_open() {
        let project = temp_dir("project");
        let (state_dir, state, id) = board(CONFIG, None);
        assert_eq!(
            plan_loaded(&state, id, &state_dir, None),
            Err(SpawnError::DeskTask)
        );

        let gone = project.join("gone");
        let (state_dir, state, id) = board(CONFIG, Some(&gone));
        assert_eq!(
            plan_loaded(&state, id, &state_dir, None),
            Err(SpawnError::MissingProject(
                gone.to_string_lossy().into_owned()
            ))
        );

        let (state_dir, state, id) = board("[agent.omp]\ncommand = [\"omp\"]\n", Some(&project));
        assert_eq!(
            plan_loaded(&state, id, &state_dir, None),
            Err(SpawnError::NoAgent)
        );
        assert_eq!(
            plan_loaded(&state, id, &state_dir, Some("omp")),
            Err(SpawnError::NoTerminal)
        );

        let (state_dir, state, id) = board("[spawn]\nterminal = \"ghostty\"\n", Some(&project));
        let error = plan_loaded(&state, id, &state_dir, None).expect_err("bad table");
        assert_eq!(error.code(), "agent-config");
        assert!(error
            .to_string()
            .contains("[spawn] terminal must be a list"));
    }

    #[cfg(unix)]
    #[test]
    fn run_hands_the_terminal_a_launcher_that_starts_the_agent() {
        let project = temp_dir("project");
        let (state_dir, state, id) = board(CONFIG, Some(&project));
        let plan = plan_loaded(&state, id, &state_dir, None).expect("plan");

        let mut opened = Vec::new();
        run(&plan, &state_dir, &mut |argv, dir| {
            opened.push((argv.to_vec(), dir.to_path_buf()));
            Ok(())
        })
        .expect("spawned");

        let (argv, dir) = &opened[0];
        assert_eq!(dir, &project);
        let (terminal, launch) = argv.split_at(argv.len() - 2);
        assert_eq!(terminal, plan.terminal);
        assert_eq!(launch[0], "/bin/sh");
        let script = std::fs::read_to_string(&launch[1]).expect("launcher written");
        assert!(script.contains("export 'TSK_AGENT'='omp'\n"), "{script}");
        assert!(script.contains("\nexec 'omp' '--cwd' '"), "{script}");

        // A terminal that does not start takes its launcher back.
        let mut refused = None;
        let error = run(&plan, &state_dir, &mut |argv, _| {
            refused = argv.last().cloned();
            Err("no such terminal".into())
        })
        .expect_err("refused");
        assert_eq!(error, SpawnError::Terminal("no such terminal".into()));
        assert!(!Path::new(&refused.expect("launcher path")).exists());
    }

    #[cfg(unix)]
    #[test]
    fn a_terminal_that_fails_at_once_is_an_error() {
        let dir = temp_dir("cwd");
        assert_eq!(open_terminal(&["true".into()], &dir), Ok(()));
        let failed = open_terminal(&["false".into()], &dir).expect_err("exit 1");
        assert!(failed.starts_with("false exited with"), "{failed}");
        let missing = open_terminal(&["tsk-no-such-terminal".into()], &dir).expect_err("missing");
        assert!(
            missing.starts_with("could not run tsk-no-such-terminal"),
            "{missing}"
        );
    }
}
