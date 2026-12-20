//! Data-driven agent specifications, skill selection types, and target path resolution.

use std::env;
use std::path::{Path, PathBuf};

use crate::cli::guide::{COORDINATOR_MD, SKILL_MD};

use super::omp::{omp_agent_dir, omp_skills_display_path};
use super::{usage, Error, USAGE};

pub(super) const SKILL_FOLDER: &str = "tsk-cli";
pub(super) const COORDINATOR_FOLDER: &str = "tsk-coordinator";
pub(super) const SKILL_FILE: &str = "SKILL.md";

/// Every skill `tsk setup` installs, tsk-cli first. They share one `version:` but install
/// separately (`Selection`); the installer probes keep one row per agent.
pub(super) const SKILLS: [(&str, &str); 2] = [
    (SKILL_FOLDER, SKILL_MD),
    (COORDINATOR_FOLDER, COORDINATOR_MD),
];

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum AgentSkillsRoot {
    HomeSuffix(&'static str),
    Omp,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum AgentMarker {
    HomeSuffix(&'static str),
    Omp,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum CliProbe {
    None,
    File(&'static str),
    Executable(&'static str),
}

pub(super) struct AgentSpec {
    pub(super) id: &'static str,
    pub(super) make_target: fn() -> Target,
    pub(super) skills_root: AgentSkillsRoot,
    pub(super) marker: AgentMarker,
    pub(super) cli: CliProbe,
}

pub(super) const AGENT_SPECS: &[AgentSpec] = &[
    AgentSpec {
        id: "claude",
        make_target: || Target::Claude,
        skills_root: AgentSkillsRoot::HomeSuffix(".claude/skills"),
        marker: AgentMarker::HomeSuffix(".claude"),
        cli: CliProbe::File("claude"),
    },
    AgentSpec {
        id: "pi",
        make_target: || Target::Pi,
        skills_root: AgentSkillsRoot::HomeSuffix(".pi/agent/skills"),
        marker: AgentMarker::HomeSuffix(".pi"),
        cli: CliProbe::None,
    },
    AgentSpec {
        id: "omp",
        make_target: || Target::Omp,
        skills_root: AgentSkillsRoot::Omp,
        marker: AgentMarker::Omp,
        cli: CliProbe::Executable("omp"),
    },
    AgentSpec {
        id: "cursor",
        make_target: || Target::Cursor,
        skills_root: AgentSkillsRoot::HomeSuffix(".cursor/skills"),
        marker: AgentMarker::HomeSuffix(".cursor"),
        cli: CliProbe::File("cursor"),
    },
    AgentSpec {
        id: "grok",
        make_target: || Target::Grok,
        skills_root: AgentSkillsRoot::HomeSuffix(".grok/skills"),
        marker: AgentMarker::HomeSuffix(".grok"),
        cli: CliProbe::None,
    },
    AgentSpec {
        id: "codex",
        make_target: || Target::Codex,
        skills_root: AgentSkillsRoot::HomeSuffix(".agents/skills"),
        marker: AgentMarker::HomeSuffix(".codex"),
        cli: CliProbe::File("codex"),
    },
    // OpenCode-native global skills root per https://opencode.ai/docs/skills/
    // (project-local `.opencode/skills` is intentionally out of scope).
    AgentSpec {
        id: "opencode",
        make_target: || Target::OpenCode,
        skills_root: AgentSkillsRoot::HomeSuffix(".config/opencode/skills"),
        marker: AgentMarker::HomeSuffix(".config/opencode"),
        cli: CliProbe::File("opencode"),
    },
];

pub(super) fn spec_by_id(id: &str) -> Option<&'static AgentSpec> {
    AGENT_SPECS.iter().find(|spec| spec.id == id)
}

pub(super) fn named_target(id: &str) -> Result<Target, Error> {
    spec_by_id(id)
        .map(|spec| (spec.make_target)())
        .ok_or_else(usage)
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Target {
    Claude,
    Pi,
    Omp,
    Cursor,
    Grok,
    Codex,
    OpenCode,
    SkillDir(PathBuf),
}

impl Target {
    pub(super) fn spec(&self) -> Option<&'static AgentSpec> {
        if matches!(self, Self::SkillDir(_)) {
            return None;
        }
        AGENT_SPECS
            .iter()
            .find(|spec| (spec.make_target)() == *self)
    }

    pub fn name(&self) -> &str {
        self.spec().map_or("skill-dir", |spec| spec.id)
    }

    pub fn skills_root(&self) -> Result<PathBuf, Error> {
        match self {
            Self::SkillDir(path) => Ok(path.clone()),
            _ => match self.spec().expect("named target has spec").skills_root {
                AgentSkillsRoot::HomeSuffix(suffix) => Ok(home_dir()?.join(suffix)),
                AgentSkillsRoot::Omp => Ok(omp_agent_dir()?.join("skills")),
            },
        }
    }

    pub fn skill_path(&self) -> Result<PathBuf, Error> {
        Ok(self.skills_root()?.join(SKILL_FOLDER).join(SKILL_FILE))
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SkillState {
    Missing,
    Current,
    Outdated,
    Blocked,
}

/// One installed skill file: the tsk skill's fields on `AgentStatus` summarize all of them.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SkillFileStatus {
    pub name: &'static str,
    pub path: PathBuf,
    pub installed_version: Option<String>,
    pub state: SkillState,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AgentStatus {
    pub id: String,
    pub skills_root: PathBuf,
    pub skill_path: PathBuf,
    pub present: bool,
    pub installed_version: Option<String>,
    /// Blocked when any skill is, missing when none is installed, outdated when an
    /// installed one is, else current: a skill left out never makes the agent outdated.
    pub state: SkillState,
    pub skills: Vec<SkillFileStatus>,
}

/// Which skills one setup run installs or refreshes.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Selection {
    /// tsk-cli only, the default.
    Cli,
    /// tsk-coordinator only.
    Coordinator,
    /// Both skills.
    All,
    /// Only the skills already on disk: an update never adds one the user left out.
    Installed,
}

impl Selection {
    pub(super) fn flag(arg: &str) -> Option<Self> {
        match arg {
            "--cli" => Some(Self::Cli),
            "--coordinator" => Some(Self::Coordinator),
            "--all" => Some(Self::All),
            "--installed" => Some(Self::Installed),
            _ => None,
        }
    }

    /// `None` is no selector flag: tsk-cli only, with a hint about the other skill.
    pub fn or_default(select: Option<Self>) -> Self {
        select.unwrap_or(Self::Cli)
    }
}

/// One install: the skills it wrote under `root`, and the skills still absent there.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct InstallOutcome {
    pub root: PathBuf,
    /// Each skill written, in install order, and whether it replaced a file.
    pub written: Vec<(&'static str, bool)>,
    /// Skills not on disk after this run, because the selection left them out.
    pub missing: Vec<&'static str>,
}

impl InstallOutcome {
    /// The first skill written: tsk-cli whenever this run wrote it.
    pub fn path(&self) -> PathBuf {
        let name = self.written.first().map_or(SKILL_FOLDER, |(name, _)| name);
        self.root.join(name).join(SKILL_FILE)
    }

    pub fn kind(&self) -> &'static str {
        if self.written.iter().any(|(_, replaced)| *replaced) {
            "updated"
        } else {
            "written"
        }
    }

    /// The skills directory holding every written skill.
    pub fn skills_root(&self) -> &Path {
        &self.root
    }

    /// Each written skill file, tsk-cli first.
    pub fn skill_paths(&self) -> Vec<PathBuf> {
        self.written
            .iter()
            .map(|(name, _)| self.root.join(name).join(SKILL_FILE))
            .collect()
    }

    /// The written skills by name, for human output: `tsk-cli, tsk-coordinator`.
    pub fn skill_names(&self) -> String {
        self.written
            .iter()
            .map(|(name, _)| *name)
            .collect::<Vec<_>>()
            .join(", ")
    }

    /// tsk-coordinator is still absent: the default run suggests `--coordinator`.
    pub fn lacks_coordinator(&self) -> bool {
        self.missing.contains(&COORDINATOR_FOLDER)
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct BatchResult {
    pub applied: Vec<(String, InstallOutcome)>,
    pub skipped_current: Vec<String>,
    /// With `--installed`: agents with no tsk skill on disk, left alone.
    pub not_installed: Vec<String>,
    pub blocked: Vec<String>,
    pub declined: bool,
    pub none_detected: bool,
}

pub fn list_text() -> String {
    let home = home_dir().ok();
    let display = |suffix: &str| match &home {
        Some(home) => {
            let mut path = home.clone();
            for component in suffix.split('/') {
                path.push(component);
            }
            crate::text::terminal_text(&path.display().to_string())
        }
        None => {
            #[cfg(windows)]
            let root = "%USERPROFILE%";
            #[cfg(not(windows))]
            let root = "$HOME";
            format!("{root}/{suffix}")
        }
    };
    let rows: String = AGENT_SPECS
        .iter()
        .map(|spec| {
            let path = match spec.skills_root {
                AgentSkillsRoot::HomeSuffix(suffix) => display(suffix),
                AgentSkillsRoot::Omp => omp_skills_display_path(),
            };
            format!("{:<10}{path}\n", spec.id)
        })
        .collect();
    format!(
        "{USAGE}\n\n\
         On a TTY, bare `tsk setup` detects agents and asks about each skill in turn:\n\
         tsk-cli, then tsk-coordinator. The other forms install tsk-cli by default;\n\
         --coordinator picks tsk-coordinator, --all both, --installed only the skills\n\
         already there.\n\
         herdr     register the plugin and shortcuts for this installed binary\n\
         rex       add the board and quick-capture keys to the Rex config\n\
         agents    detect agents; --yes installs or updates without asking\n\
         {rows}\
         --skill-dir <path>  write the chosen skills as <path>/<skill>/SKILL.md\n\
         --detected-ids      print detected agent ids (for installers)\n"
    )
}

pub(super) fn home_dir() -> Result<PathBuf, Error> {
    #[cfg(unix)]
    {
        if let Some(home) = env::var_os("HOME").filter(|value| !value.is_empty()) {
            return Ok(PathBuf::from(home));
        }
    }
    #[cfg(windows)]
    {
        // Agent skill paths (.claude/skills, .pi/agent/skills, etc.) live in the user's
        // home directory. HOME is checked first (tests and Unix-derived tools set it);
        // USERPROFILE is the Windows home, not LOCALAPPDATA (app data).
        if let Some(home) = env::var_os("HOME").filter(|value| !value.is_empty()) {
            return Ok(PathBuf::from(home));
        }
        if let Some(userprofile) = env::var_os("USERPROFILE").filter(|value| !value.is_empty()) {
            return Ok(PathBuf::from(userprofile));
        }
    }
    Err(Error::Home)
}
