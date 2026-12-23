//! The notice that an installed skill is older than the one this tsk ships.

use std::fs;
use std::io::{self, Write};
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
    remember(state_dir, &record, embedded).ok()?;
    notice
}

/// Write the record beside itself and rename it into place. A link under either name is replaced,
/// never written through: the folder holds the board.
fn remember(state_dir: &Path, record: &Path, embedded: &str) -> io::Result<()> {
    let tmp = state_dir.join(format!(".{SKILL_NOTICE_FILE}.tmp.{}", std::process::id()));
    // Left by a tsk that was stopped here, with the same process id.
    let _ = fs::remove_file(&tmp);
    let written = fsperm::create_new_private_file(&tmp)
        .and_then(|mut file| file.write_all(embedded.as_bytes()))
        .and_then(|()| fsperm::replace_file(&tmp, record));
    if written.is_err() {
        let _ = fs::remove_file(&tmp);
    }
    written
}

/// Names the agents `tsk setup agents --yes --installed` brings forward. It skips an agent with a
/// skill behind a symlink. It writes this tsk's version over every other one, so a newer skill
/// anywhere ends the notice: the newer tsk that installed it gives its own.
fn outdated_line(agents: &[AgentStatus], embedded: &str) -> Option<String> {
    let newer_here = agents
        .iter()
        .flat_map(|agent| &agent.skills)
        .filter_map(|skill| skill.installed_version.as_deref())
        .any(|installed| is_newer(installed, embedded));
    let behind: Vec<&str> = agents
        .iter()
        .filter(|agent| agent.state == SkillState::Outdated)
        .map(|agent| agent.id.as_str())
        .collect();
    if newer_here || behind.is_empty() {
        return None;
    }
    Some(format!(
        "tsk: the agent skill is out of date for {}. Update it with: tsk setup agents --yes --installed\n",
        behind.join(", ")
    ))
}
