//! Transactional skill installation, version parsing, and symlink-safe file replacement.

use std::fs;
use std::io::{self, BufRead, Write};
use std::path::Path;

use crate::cli::guide::SKILL_MD;

use super::probe::{detect, detect_with_search, skill_detail, CliSearchPath};
use super::specs::{
    list_text, named_target, BatchResult, InstallOutcome, Selection, SkillState, Target,
    COORDINATOR_FOLDER, SKILLS, SKILL_FILE, SKILL_FOLDER,
};
use super::{usage, Error};

pub fn embedded_skill_version() -> String {
    frontmatter_version(SKILL_MD).expect("embedded SKILL.md must declare version")
}

pub fn frontmatter_version(md: &str) -> Option<String> {
    let rest = md.strip_prefix("---\n")?;
    let close = rest.find("\n---\n")?;
    let yaml = &rest[..close];
    for line in yaml.lines() {
        let line = line.trim();
        let Some(value) = line.strip_prefix("version:") else {
            continue;
        };
        let value = value.trim().trim_matches('"').trim_matches('\'');
        return normalize_version(value);
    }
    None
}

pub(super) fn normalize_version(raw: &str) -> Option<String> {
    let value = raw.strip_prefix('v').unwrap_or(raw).trim();
    let mut parts = value.split('.');
    let major = parts.next()?;
    let minor = parts.next()?;
    let patch = parts.next()?;
    if parts.next().is_some() {
        return None;
    }
    if [major, minor, patch]
        .iter()
        .any(|part| part.is_empty() || !part.chars().all(|c| c.is_ascii_digit()))
    {
        return None;
    }
    Some(format!("{major}.{minor}.{patch}"))
}

pub fn install(target: &Target, force: bool, select: Selection) -> Result<InstallOutcome, Error> {
    let root = target.skills_root()?;
    if root.as_os_str().is_empty() {
        return Err(usage());
    }
    refuse_symlink(&root)?;
    let embedded = embedded_skill_version();
    let mut considered = Vec::new();
    let mut missing = Vec::new();
    let mut pending = Vec::new();
    for (name, contents) in SKILLS {
        let folder = root.join(name);
        let dest = folder.join(SKILL_FILE);
        let wanted = match select {
            Selection::Cli => name == SKILL_FOLDER,
            Selection::Coordinator => name == COORDINATOR_FOLDER,
            Selection::All | Selection::Installed => true,
        };
        if !wanted {
            if !path_present(&dest)? {
                missing.push(name);
            }
            continue;
        }
        refuse_symlink(&folder)?;
        refuse_symlink(&dest)?;
        let installed = if path_present(&dest)? {
            let existing = fs::read_to_string(&dest).map_err(io_error)?;
            Some(frontmatter_version(&existing))
        } else {
            None
        };
        if installed.is_none() && select == Selection::Installed {
            missing.push(name);
            continue;
        }
        considered.push(name);
        let current = matches!(&installed, Some(Some(version)) if *version == embedded);
        if force || !current {
            pending.push((name, folder, dest, contents, installed.is_some()));
        }
    }
    let Some(first) = considered.first() else {
        return Err(Error::NotInstalled(root));
    };
    if pending.is_empty() {
        return Err(Error::Exists(root.join(first).join(SKILL_FILE)));
    }

    let mut written = Vec::new();
    for (name, folder, dest, contents, replaced) in pending {
        fs::create_dir_all(&folder).map_err(io_error)?;
        refuse_symlink(&root)?;
        refuse_symlink(&folder)?;
        refuse_symlink(&dest)?;
        write_replace(&folder, &dest, contents)?;
        written.push((name, replaced));
    }
    Ok(InstallOutcome {
        root,
        written,
        missing,
    })
}

pub fn install_detected(force: bool, select: Selection) -> Result<BatchResult, Error> {
    let detected = detect()?;
    let mut result = BatchResult {
        applied: Vec::new(),
        skipped_current: Vec::new(),
        not_installed: Vec::new(),
        blocked: Vec::new(),
        declined: false,
        none_detected: detected.is_empty(),
    };
    for status in detected {
        if status.state == SkillState::Blocked {
            result.blocked.push(status.id);
            continue;
        }
        let target = named_target(&status.id)?;
        match install(&target, force, select) {
            Ok(outcome) => result.applied.push((status.id, outcome)),
            Err(Error::Exists(_)) => result.skipped_current.push(status.id),
            Err(Error::NotInstalled(_)) => result.not_installed.push(status.id),
            Err(error) => return Err(error),
        }
    }
    Ok(result)
}

pub fn run_interactive_batch(
    reader: &mut impl BufRead,
    writer: &mut impl Write,
    interactive: bool,
) -> Result<BatchResult, Error> {
    run_interactive_batch_with_search(reader, writer, interactive, &CliSearchPath::from_env())
}

/// Asks one `[y/N]` question; end of input is `Error::Ended`.
fn ask(reader: &mut impl BufRead, writer: &mut impl Write, question: &str) -> Result<bool, Error> {
    let _ = write!(writer, "{question}");
    let _ = writer.flush();
    let mut line = String::new();
    if reader.read_line(&mut line).map_err(io_error)? == 0 {
        return Err(Error::Ended);
    }
    Ok(matches!(line.trim(), "y" | "Y" | "yes" | "YES"))
}

pub(super) fn run_interactive_batch_with_search(
    reader: &mut impl BufRead,
    writer: &mut impl Write,
    interactive: bool,
    search: &CliSearchPath,
) -> Result<BatchResult, Error> {
    let detected = detect_with_search(search)?;
    let mut result = BatchResult {
        applied: Vec::new(),
        skipped_current: Vec::new(),
        not_installed: Vec::new(),
        blocked: Vec::new(),
        declined: false,
        none_detected: detected.is_empty(),
    };
    if detected.is_empty() {
        let _ = write!(writer, "{}", list_text());
        let _ = writeln!(
            writer,
            "\nNo agent skill roots detected.\nRun `tsk setup herdr` to register the Herdr plugin."
        );
        return Ok(result);
    }

    let embedded = embedded_skill_version();
    let _ = writeln!(writer, "Detected agents:");
    // Per skill (tsk-cli, then tsk-coordinator): the agents it is missing or outdated on.
    let mut needs: [Vec<String>; 2] = [Vec::new(), Vec::new()];
    for status in &detected {
        let detail = if status.state == SkillState::Blocked {
            "blocked (symlink)".to_string()
        } else {
            status
                .skills
                .iter()
                .map(|skill| skill_detail(skill, &embedded))
                .collect::<Vec<_>>()
                .join(", ")
        };
        let _ = writeln!(
            writer,
            "  {:<8} {}  ({detail})",
            status.id,
            crate::text::terminal_text(&status.skills_root.display().to_string())
        );
        if status.state == SkillState::Blocked {
            result.blocked.push(status.id.clone());
            continue;
        }
        for (slot, skill) in needs.iter_mut().zip(&status.skills) {
            if matches!(skill.state, SkillState::Missing | SkillState::Outdated) {
                slot.push(status.id.clone());
            }
        }
        if needs.iter().all(|slot| slot.last() != Some(&status.id)) {
            result.skipped_current.push(status.id.clone());
        }
    }

    if needs.iter().all(Vec::is_empty) {
        let _ = writeln!(
            writer,
            "All detected agent skills are current (v{embedded})."
        );
        return Ok(result);
    }

    if !interactive {
        let _ = writeln!(
            writer,
            "Skipping agent skill setup (no TTY). Run:\n  tsk setup\nor:\n  tsk setup agents --yes --all"
        );
        result.declined = true;
        return Ok(result);
    }

    // Two independent questions, both asked before anything is written.
    let mut answers = [false, false];
    for ((answer, slot), (name, _)) in answers.iter_mut().zip(&needs).zip(SKILLS) {
        if !slot.is_empty() {
            *answer = ask(
                reader,
                writer,
                &format!("Install or update {name} for {}? [y/N] ", slot.join(", ")),
            )?;
        }
    }
    for ((answer, slot), (name, _)) in answers.iter().zip(&needs).zip(SKILLS) {
        if !answer && !slot.is_empty() {
            let flag = if name == SKILL_FOLDER {
                "--cli"
            } else {
                "--coordinator"
            };
            let _ = writeln!(
                writer,
                "Skipped {name}. Run later:\n  tsk setup agents --yes {flag}"
            );
        }
    }

    for status in &detected {
        let wants = |index: usize| answers[index] && needs[index].contains(&status.id);
        let select = match (wants(0), wants(1)) {
            (true, true) => Selection::All,
            (true, false) => Selection::Cli,
            (false, true) => Selection::Coordinator,
            (false, false) => continue,
        };
        let target = named_target(&status.id)?;
        let outcome = install(&target, false, select)?;
        result.applied.push((status.id.clone(), outcome));
    }
    result.declined = result.applied.is_empty();
    Ok(result)
}

pub(super) fn is_symlink(path: &Path) -> Result<bool, Error> {
    match fs::symlink_metadata(path) {
        Ok(meta) => Ok(crate::fsperm::is_reparse_or_symlink(&meta)),
        Err(error) if error.kind() == io::ErrorKind::NotFound => Ok(false),
        Err(error) => Err(io_error(error)),
    }
}

pub(super) fn path_present(path: &Path) -> Result<bool, Error> {
    match fs::symlink_metadata(path) {
        Ok(_) => Ok(true),
        Err(error) if error.kind() == io::ErrorKind::NotFound => Ok(false),
        Err(error) => Err(io_error(error)),
    }
}

/// Write `contents` to a fresh sibling file and rename it over `dest`, so an interrupted
/// install leaves the agent's previous skill intact rather than a truncated one.
fn write_replace(folder: &Path, dest: &Path, contents: &str) -> Result<(), Error> {
    let staged = folder.join(format!(".{SKILL_FILE}.tmp.{}", std::process::id()));
    // `create_new` is O_CREAT|O_EXCL: it refuses an existing entry of any kind, so a
    // planted symlink at the staging name is an error rather than a write through it.
    // A stale regular file from a killed run is removed once (never a symlink), then retried.
    let open = || {
        let mut options = fs::OpenOptions::new();
        options.write(true).create_new(true);
        #[cfg(unix)]
        {
            use std::os::unix::fs::OpenOptionsExt;
            options.mode(0o644);
        }
        options.open(&staged)
    };
    let mut file = match open() {
        Ok(file) => file,
        Err(error) if error.kind() == io::ErrorKind::AlreadyExists => {
            let stale = fs::symlink_metadata(&staged).map_err(io_error)?;
            if !stale.file_type().is_file() {
                // Not ours: leave it in place and say so.
                return Err(Error::Symlink(staged));
            }
            fs::remove_file(&staged).map_err(io_error)?;
            open().map_err(io_error)?
        }
        Err(error) => return Err(io_error(error)),
    };
    // From here the staging file is ours; remove it on any failure.
    let result = (|| {
        io::Write::write_all(&mut file, contents.as_bytes()).map_err(io_error)?;
        crate::fsperm::sync_file(&file).map_err(io_error)?;
        crate::fsperm::replace_file(&staged, dest).map_err(io_error)
    })();
    if result.is_err() {
        let _ = fs::remove_file(&staged);
    }
    result
}

fn refuse_symlink(path: &Path) -> Result<(), Error> {
    match fs::symlink_metadata(path) {
        Ok(meta) if crate::fsperm::is_reparse_or_symlink(&meta) => {
            Err(Error::Symlink(path.to_path_buf()))
        }
        Ok(_) => Ok(()),
        Err(error) if error.kind() == io::ErrorKind::NotFound => Ok(()),
        Err(error) => Err(io_error(error)),
    }
}

pub(super) fn io_error(error: io::Error) -> Error {
    Error::Io(format!("could not write skill: {error}"))
}
