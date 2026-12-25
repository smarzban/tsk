//! Agent CLI detection, installed skill status probing, and probe output formatting.

use std::env;
use std::fs;
use std::path::Path;

use super::omp::omp_config_root;
use super::specs::{
    home_dir, AgentMarker, AgentSpec, AgentStatus, CliProbe, SkillFileStatus, SkillState, Target,
    AGENT_SPECS, SKILLS, SKILL_FILE, SKILL_FOLDER,
};
use super::tx::{embedded_skill_version, frontmatter_version, io_error, is_symlink, path_present};
use super::Error;

pub fn detect() -> Result<Vec<AgentStatus>, Error> {
    detect_with_search(&CliSearchPath::from_env())
}

pub(super) fn detect_with_search(search: &CliSearchPath) -> Result<Vec<AgentStatus>, Error> {
    let home = home_dir()?;
    let embedded = embedded_skill_version();
    let mut out = Vec::new();
    for spec in AGENT_SPECS {
        let target = (spec.make_target)();
        let skills_root = match target.skills_root() {
            Ok(path) => path,
            Err(Error::InvalidOmpProfile(_)) if target == Target::Omp => continue,
            Err(error) => return Err(error),
        };
        let skill_path = skills_root.join(SKILL_FOLDER).join(SKILL_FILE);
        if !agent_present(&home, spec, &skills_root, search) {
            continue;
        }
        let root_blocked = is_symlink(&skills_root)?;
        let mut skills = Vec::new();
        for (name, _) in SKILLS {
            let path = skills_root.join(name).join(SKILL_FILE);
            let (installed_version, state) =
                match skill_status(root_blocked, &skills_root.join(name), &path)? {
                    SkillStatusDetail::Blocked => (None, SkillState::Blocked),
                    SkillStatusDetail::Missing => (None, SkillState::Missing),
                    SkillStatusDetail::Ready { version } => {
                        let state = match &version {
                            Some(v) if v.as_str() == embedded.as_str() => SkillState::Current,
                            _ => SkillState::Outdated,
                        };
                        (version, state)
                    }
                };
            skills.push(SkillFileStatus {
                name,
                path,
                installed_version,
                state,
            });
        }
        let state = agent_state(&skills);
        // The probe row names the skill that decided the state: the blocked or outdated
        // one, else the first installed, else tsk-cli.
        let shown = skills
            .iter()
            .find(|skill| skill.state == state)
            .unwrap_or(&skills[0]);
        let (skill_path, installed_version) = if state == SkillState::Missing {
            (skill_path, None)
        } else {
            (shown.path.clone(), shown.installed_version.clone())
        };
        out.push(AgentStatus {
            id: spec.id.to_string(),
            skills_root,
            skill_path,
            present: true,
            installed_version,
            state,
            skills,
        });
    }
    Ok(out)
}

pub(super) fn agent_state(skills: &[SkillFileStatus]) -> SkillState {
    let any = |state| skills.iter().any(|skill| skill.state == state);
    if any(SkillState::Blocked) {
        SkillState::Blocked
    } else if any(SkillState::Outdated) {
        SkillState::Outdated
    } else if any(SkillState::Current) {
        SkillState::Current
    } else {
        SkillState::Missing
    }
}

pub fn detected_ids() -> Result<Vec<String>, Error> {
    Ok(detect()?.into_iter().map(|agent| agent.id).collect())
}

/// Installer probe for `tsk update`: a tab-separated table a POSIX shell can read with
/// `awk -F'\t'`. The first line is `embedded\t<version>`; each following line is
/// `<id>\t<state>\t<installed version or ->\t<skill path>`. States are `missing`,
/// `current`, `outdated`, and `blocked-symlink`, the same words as `--json`.
pub fn skill_states_text() -> Result<String, Error> {
    let mut out = format!("embedded\t{}\n", embedded_skill_version());
    for agent in detect()? {
        let state = state_word(agent.state);
        // The path is display-only; a tab or newline inside it would forge a row.
        let path: String = agent
            .skill_path
            .display()
            .to_string()
            .chars()
            .map(|c| if c.is_control() { '?' } else { c })
            .collect();
        out.push_str(&format!(
            "{}\t{}\t{}\t{}\n",
            agent.id,
            state,
            agent.installed_version.as_deref().unwrap_or("-"),
            path
        ));
    }
    Ok(out)
}

/// One skill's state in the detected-agents listing: `tsk-cli v1.8.0 → v1.9.0`.
pub(super) fn skill_detail(skill: &SkillFileStatus, embedded: &str) -> String {
    let state = match skill.state {
        SkillState::Missing => "not installed".to_string(),
        SkillState::Current => format!("current v{embedded}"),
        SkillState::Outdated => match &skill.installed_version {
            Some(v) if v != embedded => format!("v{v} → v{embedded}"),
            _ => format!("update to v{embedded}"),
        },
        SkillState::Blocked => "blocked (symlink)".to_string(),
    };
    format!("{} {state}", skill.name)
}

pub fn detection_json() -> Result<String, Error> {
    let agents = detect()?;
    let payload = serde_json::json!({
        "outcome": "detected",
        "embedded_skill_version": embedded_skill_version(),
        "agents": agents.iter().map(|agent| serde_json::json!({
            "id": agent.id,
            "present": agent.present,
            "skills_root": agent.skills_root.display().to_string(),
            "skill_path": agent.skill_path.display().to_string(),
            "installed_version": agent.installed_version,
            "state": state_word(agent.state),
            "skills": agent.skills.iter().map(|skill| serde_json::json!({
                "name": skill.name,
                "path": skill.path.display().to_string(),
                "installed_version": skill.installed_version,
                "state": state_word(skill.state),
            })).collect::<Vec<_>>(),
        })).collect::<Vec<_>>(),
    });
    Ok(format!("{payload}\n"))
}

fn state_word(state: SkillState) -> &'static str {
    match state {
        SkillState::Missing => "missing",
        SkillState::Current => "current",
        SkillState::Outdated => "outdated",
        SkillState::Blocked => "blocked-symlink",
    }
}

fn agent_present(
    home: &Path,
    spec: &AgentSpec,
    skills_root: &Path,
    search: &CliSearchPath,
) -> bool {
    let marker = match spec.marker {
        AgentMarker::HomeSuffix(suffix) => home.join(suffix),
        AgentMarker::Omp => omp_config_root().unwrap_or_else(|_| home.join(".omp")),
    };
    let omp_agent_dir_present =
        spec.marker == AgentMarker::Omp && skills_root.parent().is_some_and(real_dir);
    real_dir(&marker)
        || real_dir(skills_root)
        || omp_agent_dir_present
        || match spec.cli {
            CliProbe::File(name) => search.cli_on_path(name),
            CliProbe::Executable(name) => search.executable_cli_on_path(name),
            CliProbe::None => false,
        }
}

fn real_dir(path: &Path) -> bool {
    match fs::symlink_metadata(path) {
        Ok(meta) => meta.is_dir() && !meta.file_type().is_symlink(),
        Err(_) => false,
    }
}

/// Whether `name` is a program this process finds on `PATH`.
pub(crate) fn program_on_path(name: &str) -> bool {
    CliSearchPath::from_env().executable_cli_on_path(name)
}

// Snapshot the process search path at the entry point. Tests inject their own
// search path instead of changing PATH/PATHEXT for concurrent subprocess users.
pub(super) struct CliSearchPath {
    pub(super) path: Option<std::ffi::OsString>,
    #[cfg(windows)]
    pub(super) extensions: std::ffi::OsString,
}

impl CliSearchPath {
    pub(super) fn from_env() -> Self {
        Self {
            path: env::var_os("PATH"),
            #[cfg(windows)]
            extensions: env::var_os("PATHEXT").unwrap_or_else(|| ".COM;.EXE;.BAT;.CMD".into()),
        }
    }

    /// A file on PATH, or a symlink to one: package managers install most agent CLIs as a
    /// link. A dangling link, or one to a directory, is not a CLI.
    pub(super) fn cli_on_path(&self, name: &str) -> bool {
        self.contains(name, |candidate| {
            fs::metadata(candidate).is_ok_and(|meta| meta.is_file())
        })
    }

    fn executable_cli_on_path(&self, name: &str) -> bool {
        self.contains(name, |candidate| {
            fs::metadata(candidate).is_ok_and(|meta| executable_file(&meta))
        })
    }

    fn contains(&self, name: &str, predicate: impl Fn(&Path) -> bool) -> bool {
        let Some(path) = &self.path else {
            return false;
        };
        for directory in env::split_paths(path) {
            if predicate(&directory.join(name)) {
                return true;
            }
            #[cfg(windows)]
            for extension in self.extensions.to_string_lossy().split(';') {
                let extension = extension.trim();
                if extension.is_empty() {
                    continue;
                }
                let extension = extension.strip_prefix('.').unwrap_or(extension);
                if predicate(&directory.join(name).with_extension(extension)) {
                    return true;
                }
            }
        }
        false
    }
}

fn executable_file(meta: &fs::Metadata) -> bool {
    if !meta.is_file() {
        return false;
    }
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        meta.permissions().mode() & 0o111 != 0
    }
    #[cfg(not(unix))]
    {
        true
    }
}

enum SkillStatusDetail {
    Missing,
    Blocked,
    Ready { version: Option<String> },
}

fn skill_status(
    root_blocked: bool,
    folder: &Path,
    dest: &Path,
) -> Result<SkillStatusDetail, Error> {
    if root_blocked || is_symlink(folder)? || is_symlink(dest)? {
        return Ok(SkillStatusDetail::Blocked);
    }
    if !path_present(dest)? {
        return Ok(SkillStatusDetail::Missing);
    }
    let text = fs::read_to_string(dest).map_err(io_error)?;
    Ok(SkillStatusDetail::Ready {
        version: frontmatter_version(&text),
    })
}
