//! Finding repositories, and telling what they are clones of.

use std::collections::BTreeSet;
use std::path::{Path, PathBuf};

use crate::domain::RepositoryOrigin;
use crate::repository::repository_origin;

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

/// What the repository at `directory` is a clone of, by its `origin` remote alone; nothing when it
/// is no repository.
pub(super) fn origin(directory: &Path) -> Option<RepositoryOrigin> {
    is_repository(directory)
        .then(|| repository_origin(directory))
        .flatten()
}
