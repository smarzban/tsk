//! Finding repositories, and telling whether two are clones of one.

use std::collections::BTreeSet;
use std::path::{Path, PathBuf};
use std::time::Duration;

use crate::process;

/// How deep under an allowed root a repository is looked for.
const DEPTH: usize = 4;
/// The most directories one search opens, so a root like `/` still answers.
const DIRECTORIES: usize = 5_000;

/// The git repositories at or under `roots`, in path order. A repository is not searched
/// further, and hidden directories and links are skipped.
pub(super) fn repositories_under(roots: &[PathBuf]) -> Vec<PathBuf> {
    let mut found = BTreeSet::new();
    let mut opened = 0;
    // Breadth first, so a limit cuts the deepest directories.
    let mut level: Vec<PathBuf> = roots.to_vec();
    for _ in 0..=DEPTH {
        let mut below = Vec::new();
        for directory in level {
            if is_repository(&directory) {
                found.insert(directory);
                continue;
            }
            if opened == DIRECTORIES {
                continue;
            }
            opened += 1;
            let entries = std::fs::read_dir(&directory)
                .into_iter()
                .flatten()
                .flatten();
            below.extend(
                entries
                    .filter(|entry| entry.file_type().is_ok_and(|kind| kind.is_dir()))
                    .filter(|entry| !entry.file_name().to_string_lossy().starts_with('.'))
                    .map(|entry| entry.path()),
            );
        }
        level = below;
    }
    found.into_iter().collect()
}

pub(super) fn is_repository(directory: &Path) -> bool {
    directory.join(".git").exists()
}

/// The remotes of the repository at `directory` as [`remote_identity`] names them; none when it
/// is no repository.
pub(super) fn remotes(directory: &Path) -> BTreeSet<String> {
    if !is_repository(directory) {
        return BTreeSet::new();
    }
    let mut command = process::git_command(directory);
    command.args(["config", "--local", "--get-regexp", r"^remote\..*\.url$"]);
    let Ok(output) = process::output(&mut command, "git", Duration::from_secs(5)) else {
        return BTreeSet::new();
    };
    String::from_utf8_lossy(&output.stdout)
        .lines()
        .filter_map(|line| remote_identity(line.split_once(' ')?.1))
        .collect()
}

/// `host/owner/name` of a git remote, so the ssh and https addresses of one repository are the
/// same text. User names, passwords and ports are dropped. `None` for a path: it names a
/// repository on its own machine only.
fn remote_identity(url: &str) -> Option<String> {
    let url = url.trim();
    let (host, path) = match url.split_once("://") {
        Some((scheme, _)) if scheme.eq_ignore_ascii_case("file") => return None,
        Some((_, rest)) => rest.split_once('/')?,
        // `[user@]host:path`, unless the colon ends a drive letter or comes after a slash.
        None => url
            .split_once(':')
            .filter(|(host, _)| host.len() > 1 && !host.contains(['/', '\\']))?,
    };
    let host = host.rsplit('@').next()?;
    let host = host.split_once(':').map_or(host, |(host, _)| host);
    let path = path.split(['?', '#']).next()?.trim_matches('/');
    let path = path.strip_suffix(".git").unwrap_or(path);
    (!host.is_empty() && !path.is_empty()).then(|| format!("{host}/{path}").to_lowercase())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn every_address_of_one_repository_is_one_identity_without_credentials() {
        for url in [
            "git@github.com:Owner/Repo.git",
            "github.com:owner/repo",
            "https://github.com/owner/repo.git",
            "https://sam:s3cret@github.com/owner/repo/",
            "https://s3cret@github.com/owner/repo",
            "ssh://git@github.com:22/owner/repo.git",
            "https://github.com/owner/repo.git?token=s3cret",
        ] {
            assert_eq!(
                remote_identity(url).as_deref(),
                Some("github.com/owner/repo"),
                "{url}"
            );
        }
    }

    #[test]
    fn a_path_is_no_identity() {
        for url in [
            "/srv/repo.git",
            "../repo",
            "./a:b",
            r"C:\repos\a",
            "C:/repos/a",
            "file:///srv/repo.git",
            "https://github.com/",
            "",
        ] {
            assert_eq!(remote_identity(url), None, "{url}");
        }
    }
}
