//! Launcher script naming and shell-safe launch lines for Unix and Windows panes.

use std::path::{Path, PathBuf};

use super::{DispatchError, HostPlatform};

/// Test helper: the unwritten launcher path test hosts return so launch lines stay testable
/// across crate boundaries without changing the `DispatchHost` default for production or
/// integration hosts that expect `Err`.
#[doc(hidden)]
pub fn test_launcher_path(workspace_id: &str) -> Result<PathBuf, String> {
    let name = launcher_file_name(workspace_id, HostPlatform::Unix);
    Ok(PathBuf::from(format!("/tsk/launchers/{name}")))
}

/// A host without launchers refuses; test hosts get a path they never write, so the Unix
/// launch line stays the only thing they see.
#[cfg(not(test))]
pub(super) fn unwritten_launcher(_workspace_id: &str) -> Result<PathBuf, String> {
    Err("launchers are not supported".into())
}

#[cfg(test)]
pub(super) fn unwritten_launcher(workspace_id: &str) -> Result<PathBuf, String> {
    test_launcher_path(workspace_id)
}

/// One launcher per Herdr workspace: a relaunch in the same workspace replaces it, and cleanup
/// finds it from the dispatch record alone.
pub(super) fn launcher_file_name(workspace_id: &str, platform: HostPlatform) -> String {
    let extension = match platform {
        HostPlatform::Unix => "sh",
        HostPlatform::Windows => "ps1",
    };
    format!("{}.{extension}", launcher_stem(workspace_id))
}

/// A launcher name no other launch in `workspace_id` has. A tab that is slow to start runs its
/// launcher whenever it gets there: under a shared name that would be a later launch's.
pub(super) fn own_launcher(workspace_id: &str) -> String {
    let (own, ..) = uuid::Uuid::new_v4().as_fields();
    format!("{workspace_id}--{own:08x}")
}

/// Whether `file` is the launcher of an [`own_launcher`] of `workspace_id`.
pub(super) fn is_own_launcher(file: &str, workspace_id: &str) -> bool {
    file.strip_prefix(&launcher_stem(workspace_id))
        .and_then(|rest| rest.strip_prefix("--"))
        .and_then(|rest| rest.strip_suffix(".sh").or(rest.strip_suffix(".ps1")))
        .is_some_and(|own| own.len() == 8 && own.chars().all(|own| own.is_ascii_hexdigit()))
}

pub(super) fn launcher_stem(workspace_id: &str) -> String {
    let safe = workspace_id
        .chars()
        .map(|character| {
            if character.is_ascii_alphanumeric() || character == '-' || character == '_' {
                character
            } else {
                '_'
            }
        })
        .collect::<String>();
    format!("dispatch-{safe}")
}

/// The pane line that runs a Windows launcher. Herdr can only type a line into the pane's
/// shell, which may be Windows PowerShell, PowerShell 7, cmd, or a POSIX shell such as Git
/// Bash. The line reads literally in all of them: the trusted PowerShell by absolute path,
/// unquoted and with forward slashes, and the launcher in double quotes, refused when it holds
/// a character any of those shells would still expand inside them.
pub fn powershell_launch_line(powershell: &Path, launcher: &Path) -> Result<String, DispatchError> {
    let powershell = powershell.to_string_lossy().replace('\\', "/");
    if !windows_absolute(&powershell)
        || !powershell
            .chars()
            .all(|character| character.is_ascii_alphanumeric() || ":/._-".contains(character))
    {
        return Err(DispatchError::UnsupportedPlatform(format!(
            "Windows PowerShell at {powershell} cannot be typed safely into the pane"
        )));
    }
    let launcher = launcher.to_string_lossy().replace('\\', "/");
    if !windows_absolute(&launcher) {
        return Err(DispatchError::Host(format!(
            "launcher path {launcher} is not absolute"
        )));
    }
    if let Some(character) = launcher.chars().find(|character| {
        character.is_control() || "$`%\"!\u{201c}\u{201d}\u{201e}".contains(*character)
    }) {
        let directory = launcher
            .rsplit_once("/launchers/")
            .map_or(launcher.as_str(), |(directory, _)| directory);
        return Err(DispatchError::UnsafeStateDir(format!(
            "the state directory {directory} contains {character:?}, which the pane's shell \
             would expand; use a state directory without $ ` % \" or !"
        )));
    }
    Ok(format!(
        "{powershell} -NoProfile -ExecutionPolicy Bypass -File \"{launcher}\""
    ))
}

/// The pane line that runs a Unix launcher: `/bin/sh "<launcher>"`, the only text the pane's
/// shell parses. It reads literally in sh, bash, zsh, fish, and nushell: the launcher is
/// refused when it holds a character any of them would still expand or escape inside double
/// quotes (or bash's history expansion would read).
pub fn sh_launch_line(launcher: &Path) -> Result<String, DispatchError> {
    let launcher = launcher.to_string_lossy();
    if !launcher.starts_with('/') {
        return Err(DispatchError::Host(format!(
            "launcher path {launcher} is not absolute"
        )));
    }
    if let Some(character) = launcher.chars().find(|character| {
        character.is_control() || "$`\\\"!\u{201c}\u{201d}\u{201e}".contains(*character)
    }) {
        let directory = launcher
            .rsplit_once("/launchers/")
            .map_or(launcher.as_ref(), |(directory, _)| directory);
        return Err(DispatchError::UnsafeStateDir(format!(
            "the state directory {directory} contains {character:?}, which the pane's shell \
             would expand; use a state directory without $ ` \\ \" or !"
        )));
    }
    Ok(format!("/bin/sh \"{launcher}\""))
}

/// The argv that runs `launcher`, for a host that starts a pane with a command. `powershell` is
/// the trusted one on Windows, and `None` on Unix.
pub(super) fn launcher_command(powershell: Option<&Path>, launcher: &Path) -> Vec<String> {
    let launcher = launcher.to_string_lossy().into_owned();
    let Some(powershell) = powershell else {
        return vec!["/bin/sh".to_string(), launcher];
    };
    let mut command = vec![powershell.to_string_lossy().into_owned()];
    command.extend(["-NoProfile", "-ExecutionPolicy", "Bypass", "-File"].map(str::to_string));
    command.push(launcher);
    command
}

/// `C:/…` or `//server/share/…`, in forward-slash form.
fn windows_absolute(path: &str) -> bool {
    let bytes = path.as_bytes();
    path.starts_with("//")
        || (bytes.len() > 2 && bytes[0].is_ascii_alphabetic() && &bytes[1..3] == b":/")
}
