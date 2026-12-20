//! OMP profile and agent-directory resolution.

use std::env;
use std::path::{Component, Path, PathBuf};

use super::specs::home_dir;
use super::tx::io_error;
use super::Error;

/// Resolve OMP's active user agent directory. Named profiles are rooted under
/// `PI_CONFIG_DIR` and ignore `PI_CODING_AGENT_DIR`; the default profile honors
/// that agent-directory override, matching OMP's `getAgentDir()` contract.
pub(super) fn omp_agent_dir() -> Result<PathBuf, Error> {
    if let Some(profile) = active_omp_profile()? {
        return Ok(omp_config_root()?
            .join("profiles")
            .join(profile)
            .join("agent"));
    }
    if let Some(override_dir) = env::var_os("PI_CODING_AGENT_DIR").filter(|value| !value.is_empty())
    {
        if !profile_derived_agent_override(&override_dir)? {
            let path = PathBuf::from(override_dir);
            let absolute = if path.is_absolute() {
                path
            } else {
                env::current_dir().map_err(io_error)?.join(path)
            };
            return Ok(normalize_absolute_path(&absolute));
        }
    }
    Ok(omp_config_root()?.join("agent"))
}

pub(super) fn omp_config_root() -> Result<PathBuf, Error> {
    let config_dir = PathBuf::from(
        env::var_os("PI_CONFIG_DIR")
            .filter(|value| !value.is_empty())
            .unwrap_or_else(|| ".omp".into()),
    );
    let relative: PathBuf = config_dir
        .components()
        .filter_map(|component| match component {
            Component::Prefix(_) | Component::RootDir => None,
            Component::CurDir => None,
            Component::ParentDir => Some("..".into()),
            Component::Normal(part) => Some(part.to_owned()),
        })
        .collect();
    Ok(normalize_absolute_path(&home_dir()?.join(relative)))
}

fn profile_derived_agent_override(override_dir: &std::ffi::OsStr) -> Result<bool, Error> {
    let Some(pi_profile) = env::var_os("PI_PROFILE") else {
        return Ok(false);
    };
    let Ok(Some(pi_profile)) = normalize_omp_profile(pi_profile) else {
        return Ok(false);
    };
    let profile_agent_dir = omp_config_root()?
        .join("profiles")
        .join(pi_profile)
        .join("agent");
    Ok(Path::new(override_dir) == profile_agent_dir)
}

fn active_omp_profile() -> Result<Option<String>, Error> {
    let raw = match env::var_os("OMP_PROFILE") {
        Some(value) => Some(value),
        None => env::var_os("PI_PROFILE"),
    };
    let Some(raw) = raw else {
        return Ok(None);
    };
    normalize_omp_profile(raw)
}

fn normalize_omp_profile(raw: std::ffi::OsString) -> Result<Option<String>, Error> {
    let profile = raw
        .into_string()
        .map_err(|value| Error::InvalidOmpProfile(value.to_string_lossy().into_owned()))?;
    let profile = profile.trim();
    if profile.is_empty() || profile == "default" {
        return Ok(None);
    }
    if !valid_omp_profile(profile) {
        return Err(Error::InvalidOmpProfile(profile.to_owned()));
    }
    Ok(Some(profile.to_owned()))
}

fn valid_omp_profile(profile: &str) -> bool {
    let bytes = profile.as_bytes();
    if bytes.is_empty()
        || bytes.len() > 64
        || !(bytes[0].is_ascii_lowercase() || bytes[0].is_ascii_digit())
        || profile.ends_with('.')
        || !bytes.iter().all(|byte| {
            byte.is_ascii_lowercase() || byte.is_ascii_digit() || matches!(byte, b'.' | b'_' | b'-')
        })
    {
        return false;
    }
    let base = profile.split('.').next().unwrap_or_default();
    !matches!(base, "con" | "prn" | "aux" | "nul")
        && !(base.len() == 4
            && (base.starts_with("com") || base.starts_with("lpt"))
            && base.as_bytes()[3].is_ascii_digit())
}

fn normalize_absolute_path(path: &Path) -> PathBuf {
    debug_assert!(path.is_absolute());
    let mut normalized = PathBuf::new();
    for component in path.components() {
        match component {
            Component::Prefix(prefix) => normalized.push(prefix.as_os_str()),
            Component::RootDir => normalized.push(component.as_os_str()),
            Component::CurDir => {}
            Component::ParentDir => {
                normalized.pop();
            }
            Component::Normal(part) => normalized.push(part),
        }
    }
    normalized
}

pub(super) fn omp_skills_display_path() -> String {
    match omp_agent_dir() {
        Ok(path) => crate::text::terminal_text(&path.join("skills").display().to_string()),
        Err(Error::Home) => "$HOME/.omp/agent/skills".to_owned(),
        Err(error) => format!("<{}>", error),
    }
}
