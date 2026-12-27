//! Where on this device a command was given, as Home has it: the project that the repository here
//! is a checkout of.

use std::path::{Path, PathBuf};

use crate::domain::{DomainState, EnvId, RepositoryOrigin, TaskScope};
use crate::repository::{repository_origin, repository_root};
use crate::scope::{expand_home, remote_project_key};

/// A directory of this device that is a project, or may become one.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct Place {
    /// The one directory of its repository, or the directory itself outside Git.
    pub(crate) path: String,
    pub(crate) origin: Option<RepositoryOrigin>,
}

/// What Home knows of a [`Place`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) enum Known {
    /// It is a checkout of this project.
    Here(String),
    /// Not yet, but it is a clone of this one's repository, and of no other's.
    Clone(String),
    No,
}

impl Place {
    /// The repository that `directory` is in. `None` outside Git.
    pub(crate) fn of_repository(directory: &Path) -> Option<Self> {
        let root = repository_root(directory)?;
        Some(Self {
            origin: repository_origin(&root),
            path: root.to_string_lossy().into_owned(),
        })
    }

    /// The directory `path`, which a person named: its repository, or itself outside Git.
    pub(crate) fn named(path: &str) -> Option<Self> {
        let path = PathBuf::from(expand_home(path));
        let path = path.canonicalize().ok().filter(|path| path.is_dir())?;
        Self::of_repository(&path).or_else(|| {
            Some(Self {
                path: crate::repository::plain(path)
                    .to_string_lossy()
                    .into_owned(),
                origin: None,
            })
        })
    }

    pub(crate) fn known(&self, board: &DomainState, here: &EnvId) -> Known {
        if let Some(project) = board.project_at(here, &self.path) {
            return Known::Here(project);
        }
        let origin = self.origin.as_ref();
        match origin.map(|origin| board.projects_with_origin(origin)) {
            Some(clones) if clones.len() == 1 => Known::Clone(clones[0].to_string()),
            _ => Known::No,
        }
    }

    /// The project it is. One that Home does not know has a key that no task there has.
    pub(crate) fn scope(&self, board: &DomainState, here: &EnvId) -> TaskScope {
        let path = match self.known(board, here) {
            Known::Here(project) | Known::Clone(project) => Some(project),
            Known::No => remote_project_key(here, &self.path),
        };
        path.map_or(TaskScope::Global, |path| TaskScope::Project { path })
    }

    /// What people call it while it has no title.
    pub(crate) fn name(&self) -> &str {
        crate::scope::project_basename(&self.path)
    }
}

/// Whether `token` names a directory and not a project.
pub(crate) fn is_path(token: &str) -> bool {
    token.starts_with('~') || Path::new(token).is_absolute()
}
