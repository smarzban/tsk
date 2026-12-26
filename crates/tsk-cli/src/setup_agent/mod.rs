//! Install the embedded agent skills into a host skills directory.

mod notice;
mod omp;
mod probe;
mod specs;
mod tx;

#[cfg(test)]
mod tests;

use std::fmt;
use std::path::PathBuf;

pub use self::notice::outdated_skill_notice;
pub(crate) use self::probe::program_on_path;
pub use self::probe::{detect, detected_ids, detection_json, skill_states_text};
pub use self::specs::{
    list_text, AgentStatus, BatchResult, InstallOutcome, Selection, SkillFileStatus, SkillState,
    Target,
};
pub use self::tx::{
    embedded_skill_version, frontmatter_version, install, install_detected, run_interactive_batch,
};

use self::specs::{named_target, spec_by_id};

pub const USAGE: &str = "usage: tsk setup [--json]
       tsk setup herdr [--check]
       tsk setup rex [--check] [--board-key <key>] [--capture-key <key>]
       tsk setup agents [--yes [<skills>] [--force]] [--json]
       tsk setup <agent> [<skills>] [--force] [--json]
       tsk setup --skill-dir <path> [<skills>] [--force] [--json]
       tsk setup --detected-ids | --skill-states
       <skills>: --cli | --coordinator | --all | --installed";

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Command {
    Help,
    List {
        json: bool,
    },
    DetectedIds,
    /// Installer probe: one tab-separated line per detected agent with its skill state.
    SkillStates,
    /// Installer probe: whether both plugin commands are already bound in the Herdr config.
    HerdrCheck,
    Interactive {
        json: bool,
    },
    AgentsYes {
        json: bool,
        force: bool,
        select: Option<Selection>,
    },
    Herdr,
    /// Installer probe: whether `init.lua` loads the managed `tsk.lua`.
    RexCheck,
    Rex(crate::setup::rex::Options),
    Skill {
        target: Target,
        force: bool,
        json: bool,
        select: Option<Selection>,
    },
}

#[derive(Debug)]
pub enum Error {
    Usage(String),
    Exists(PathBuf),
    /// `--installed` found no tsk skill under this skills root.
    NotInstalled(PathBuf),
    Symlink(PathBuf),
    Home,
    Io(String),
    InvalidOmpProfile(String),
    Ended,
}

impl fmt::Display for Error {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Usage(reason) => write!(f, "{reason}"),
            Self::Exists(_) => write!(f, "skill-exists"),
            Self::NotInstalled(root) => write!(f, "no tsk skill installed in {}", root.display()),
            Self::Symlink(path) => write!(f, "refusing symlink: {}", path.display()),
            Self::Home => {
                #[cfg(windows)]
                return write!(f, "HOME and USERPROFILE are not set");
                #[cfg(not(windows))]
                write!(f, "HOME is not set")
            }
            Self::Io(detail) => write!(f, "{detail}"),
            Self::InvalidOmpProfile(profile) => write!(
                f,
                "invalid OMP profile {profile:?}; expected [a-z0-9][a-z0-9._-]{{0,63}}, not ending in a dot or using a reserved device name"
            ),
            Self::Ended => write!(f, "confirmation ended; no changes made"),
        }
    }
}

pub fn parse(args: &[String]) -> Result<Command, Error> {
    let tail = args.get(2..).unwrap_or(&[]);
    if tail.iter().any(|arg| arg == "--help" || arg == "-h") {
        return Ok(Command::Help);
    }

    let mut herdr = false;
    let mut rex = false;
    let mut rex_options = crate::setup::rex::Options::default();
    let mut agents_cmd = false;
    let mut yes = false;
    let mut force = false;
    let mut json = false;
    let mut detected_ids = false;
    let mut skill_states = false;
    let mut check = false;
    let mut agents: Vec<Target> = Vec::new();
    let mut skill_dir: Option<PathBuf> = None;
    let mut select: Option<Selection> = None;
    let mut index = 0;
    while index < tail.len() {
        let arg = tail[index].as_str();
        match arg {
            "herdr" => {
                if herdr {
                    return Err(usage());
                }
                herdr = true;
            }
            "rex" => {
                if rex {
                    return Err(usage());
                }
                rex = true;
            }
            "--board-key" | "--capture-key" => {
                index += 1;
                let Some(value) = tail.get(index) else {
                    return Err(usage());
                };
                set_key(&mut rex_options, arg, value)?;
            }
            flag if flag.starts_with("--board-key=") || flag.starts_with("--capture-key=") => {
                let (name, value) = flag.split_once('=').expect("flag has =");
                set_key(&mut rex_options, name, value)?;
            }
            "agents" => {
                if agents_cmd {
                    return Err(usage());
                }
                agents_cmd = true;
            }
            id if spec_by_id(id).is_some() => push_agent(&mut agents, named_target(id)?)?,
            "--yes" => yes = true,
            "--force" => force = true,
            "--json" => json = true,
            "--detected-ids" => detected_ids = true,
            "--skill-states" => skill_states = true,
            "--check" => check = true,
            flag if Selection::flag(flag).is_some() => {
                if select.is_some() {
                    return Err(usage());
                }
                select = Selection::flag(flag);
            }
            "--skill-dir" => {
                index += 1;
                let Some(value) = tail.get(index) else {
                    return Err(usage());
                };
                if value.is_empty() || value.starts_with('-') || skill_dir.is_some() {
                    return Err(usage());
                }
                skill_dir = Some(PathBuf::from(value));
            }
            flag if flag.starts_with("--skill-dir=") => {
                let value = &flag["--skill-dir=".len()..];
                if value.is_empty() || skill_dir.is_some() {
                    return Err(usage());
                }
                skill_dir = Some(PathBuf::from(value));
            }
            _ => return Err(usage()),
        }
        index += 1;
    }

    let key_flags = rex_options.board_key.is_some() || rex_options.capture_key.is_some();
    // A skill selector only pairs with a run that installs without asking.
    let named = agents.len() + usize::from(skill_dir.is_some());
    if select.is_some() && (rex || herdr || detected_ids || skill_states || !(yes || named > 0)) {
        return Err(usage());
    }
    if rex {
        if herdr
            || agents_cmd
            || yes
            || force
            || json
            || detected_ids
            || skill_states
            || !agents.is_empty()
            || skill_dir.is_some()
            || (check && key_flags)
        {
            return Err(usage());
        }
        return Ok(if check {
            Command::RexCheck
        } else {
            Command::Rex(rex_options)
        });
    }
    if key_flags {
        return Err(usage());
    }
    if detected_ids || skill_states {
        if herdr
            || agents_cmd
            || yes
            || force
            || json
            || check
            || !agents.is_empty()
            || skill_dir.is_some()
            || (detected_ids && skill_states)
        {
            return Err(usage());
        }
        return Ok(if detected_ids {
            Command::DetectedIds
        } else {
            Command::SkillStates
        });
    }

    if herdr {
        if named > 0 || force || json || yes || agents_cmd {
            return Err(usage());
        }
        return Ok(if check {
            Command::HerdrCheck
        } else {
            Command::Herdr
        });
    }
    if check {
        return Err(usage());
    }
    if agents_cmd {
        if named > 0 {
            return Err(usage());
        }
        if yes {
            return Ok(Command::AgentsYes {
                json,
                force,
                select,
            });
        }
        // `--force` is an unattended intent: it only pairs with `--yes`.
        if force {
            return Err(usage());
        }
        return Ok(Command::Interactive { json });
    }
    if named > 1 {
        return Err(usage());
    }
    if named == 0 {
        if force || yes {
            return Err(usage());
        }
        return Ok(Command::List { json });
    }
    if yes {
        return Err(usage());
    }
    let target = if let Some(path) = skill_dir {
        Target::SkillDir(path)
    } else {
        agents.pop().expect("one named agent")
    };
    Ok(Command::Skill {
        target,
        force,
        json,
        select,
    })
}

/// One `--board-key` or `--capture-key` value; each flag once, never empty or flag-like.
fn set_key(options: &mut crate::setup::rex::Options, flag: &str, value: &str) -> Result<(), Error> {
    let slot = if flag == "--board-key" {
        &mut options.board_key
    } else {
        &mut options.capture_key
    };
    if value.is_empty() || value.starts_with('-') || slot.is_some() {
        return Err(usage());
    }
    *slot = Some(value.to_string());
    Ok(())
}

/// Bare `tsk setup` becomes interactive on a TTY; otherwise lists guidance.
pub fn parse_bare(args: &[String], interactive: bool) -> Result<Command, Error> {
    let command = parse(args)?;
    match command {
        Command::List { json } if interactive && !json => Ok(Command::Interactive { json: false }),
        other => Ok(other),
    }
}

fn push_agent(agents: &mut Vec<Target>, target: Target) -> Result<(), Error> {
    if agents
        .iter()
        .any(|existing| existing.name() == target.name())
    {
        return Err(usage());
    }
    agents.push(target);
    Ok(())
}

pub(super) fn usage() -> Error {
    Error::Usage(USAGE.into())
}
