//! The notice that an installed skill is older than the one this tsk ships.

use std::fs;
use std::io::Write;
use std::path::Path;

use super::specs::{AgentStatus, SkillState};
use super::tx::embedded_skill_version;
use super::Error;
use crate::fsperm;
use crate::update::{is_newer, parse_semver};

/// The newest skill version this state directory looked for outdated copies of.
const SKILL_NOTICE_FILE: &str = "skill-notice";

/// One line naming the agents whose installed skill is older than this tsk's, at most once per
/// skill version. `None` for a state directory that is not there, and whenever the look or its
/// record fails: a notice that cannot be remembered would come back on every command.
pub fn outdated_skill_notice(state_dir: &Path) -> Option<String> {
    notice_with(state_dir, &embedded_skill_version(), super::detect)
}

pub(super) fn notice_with(
    state_dir: &Path,
    embedded: &str,
    look: impl FnOnce() -> Result<Vec<AgentStatus>, Error>,
) -> Option<String> {
    let record = state_dir.join(SKILL_NOTICE_FILE);
    let seen = fs::read_to_string(&record).unwrap_or_default();
    let looked = parse_semver(&seen).is_some() && !is_newer(embedded, &seen);
    if looked || !state_dir.is_dir() {
        return None;
    }
    let notice = outdated_line(&look().ok()?, embedded);
    let mut file = fsperm::create_private_file(&record).ok()?;
    file.write_all(embedded.as_bytes()).ok()?;
    notice
}

/// A copy newer than this tsk's, and one behind a symlink that tsk does not write, are not
/// outdated here: the command in the notice would not bring them forward.
fn outdated_line(agents: &[AgentStatus], embedded: &str) -> Option<String> {
    let behind: Vec<&str> = agents
        .iter()
        .filter(|agent| {
            agent.skills.iter().any(|skill| {
                skill.state == SkillState::Outdated
                    && skill
                        .installed_version
                        .as_deref()
                        .is_none_or(|installed| is_newer(embedded, installed))
            })
        })
        .map(|agent| agent.id.as_str())
        .collect();
    if behind.is_empty() {
        return None;
    }
    Some(format!(
        "tsk: the agent skill is out of date for {}. Update it with: tsk setup agents --yes --installed\n",
        behind.join(", ")
    ))
}
