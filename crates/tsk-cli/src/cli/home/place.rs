//! Where on this device a command was given, as Home has it: the project that the repository here
//! is a checkout of.

use std::path::{Path, PathBuf};

use crate::context::{resolve_repo_root, snapshot_from_env};
use crate::domain::{DomainState, EnvId, RepositoryOrigin, TaskScope};
use crate::repository::{repository_origin, repository_root};
use crate::scope::{expand_home, remote_project_key};

use super::Failure;

/// A directory of this device that is a project, or may become one.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Place {
    /// The one directory of its repository, or the directory itself outside Git.
    pub path: String,
    pub origin: Option<RepositoryOrigin>,
}

/// What Home knows of a [`Place`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Known {
    /// It is a checkout of this project.
    Here(String),
    /// Not yet, but it is a clone of this one's repository, and of no other's.
    Clone(String),
    /// It is a clone of the repository of each of these, and only a person can say which it is.
    Several(Vec<String>),
    No,
}

/// How much of a claim a board has to a [`Place`], from none to all.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
pub enum Claim {
    No,
    /// It has a project with the same origin. Anyone may clone that, here too.
    Origin,
    /// It has this very repository as a checkout. A worktree is one of its main checkout.
    Here,
}

impl Known {
    pub fn claim(&self) -> Claim {
        match self {
            Self::Here(_) => Claim::Here,
            Self::Clone(_) | Self::Several(_) => Claim::Origin,
            Self::No => Claim::No,
        }
    }

    /// Why nobody can tell which project it is, for [`Self::Several`].
    pub(crate) fn ambiguous(projects: &[String], board: &DomainState) -> Failure {
        let names = projects.iter().map(|project| board.project_name(project));
        let names: Vec<_> = names.collect();
        Failure::Refused {
            code: "ambiguous-project".into(),
            message: format!(
                "more than one project is a clone of it: {}; say which",
                names.join(", ")
            ),
        }
    }
}

impl Place {
    /// The repository that `directory` is in. `None` outside Git.
    pub fn of_repository(directory: &Path) -> Option<Self> {
        let root = repository_root(directory)?;
        Some(Self {
            origin: repository_origin(&root),
            path: root.to_string_lossy().into_owned(),
        })
    }

    /// The directory `path`, which a person named: its repository, or itself outside Git.
    pub fn named(path: &str) -> Option<Self> {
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

    pub fn known(&self, board: &DomainState, here: &EnvId) -> Known {
        if let Some(project) = board.project_at(here, &self.path) {
            return Known::Here(project);
        }
        let origin = self.origin.as_ref();
        let clones = origin.map(|origin| board.projects_with_origin(origin));
        match clones.as_deref() {
            None | Some([]) => Known::No,
            Some([only]) => Known::Clone(only.to_string()),
            Some(several) => Known::Several(several.iter().map(ToString::to_string).collect()),
        }
    }

    /// The project it is. One that Home does not know has a key that no task there has.
    pub fn scope(&self, board: &DomainState, here: &EnvId) -> TaskScope {
        let path = match self.known(board, here) {
            Known::Here(project) | Known::Clone(project) => Some(project),
            Known::Several(_) | Known::No => remote_project_key(here, &self.path),
        };
        path.map_or(TaskScope::Global, |path| TaskScope::Project { path })
    }

    /// What people call it while it has no title.
    pub fn name(&self) -> &str {
        crate::scope::project_basename(&self.path)
    }
}

/// Where a command was given, or a board opened, on this device.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Launch {
    pub place: Place,
    /// Its repository may become a project. A directory outside Git is one only where Home says so.
    pub in_git: bool,
    /// It is in a repository, and Git does not say which.
    pub is_unclear: bool,
}

impl Launch {
    /// Where this process was started, as its environment and directory say.
    pub fn here() -> Option<Self> {
        Self::of(&snapshot_from_env().this_repo?)
    }

    pub fn of(directory: &Path) -> Option<Self> {
        if let Some(place) = Place::of_repository(directory) {
            return Some(Self {
                place,
                in_git: true,
                is_unclear: false,
            });
        }
        Some(Self {
            place: Place::named(&directory.to_string_lossy())?,
            in_git: false,
            is_unclear: resolve_repo_root(directory).is_some(),
        })
    }

    /// The directory `path` that a person named. One that is not there may have been a repository.
    pub fn named(path: &str) -> Self {
        let place = Place::named(path);
        let found = place.and_then(|place| Self::of(Path::new(&place.path)));
        found.unwrap_or_else(|| Self {
            place: Place {
                path: absolute(path),
                origin: None,
            },
            in_git: false,
            is_unclear: true,
        })
    }

    /// The places that the name of `file` tells of: its repository, and each directory that it is
    /// below. None for a URL, and for what is no whole path here.
    pub fn around(file: &str) -> Vec<Self> {
        let file = Path::new(file.trim());
        if !file.has_root() {
            return Vec::new();
        }
        let mut around = Vec::new();
        for directory in file.ancestors() {
            let is_there = directory.is_dir();
            let launch = match is_there {
                true => Self::of(directory),
                // A checkout may be gone, and its Home still has it.
                false => Some(Self {
                    place: Place {
                        path: directory.to_string_lossy().into_owned(),
                        origin: None,
                    },
                    in_git: false,
                    is_unclear: false,
                }),
            };
            if let Some(launch) = launch.filter(|launch| !around.contains(launch)) {
                around.push(launch);
            }
            // What is above a repository is not what it is in.
            if around.last().is_some_and(|it: &Self| it.in_git) {
                break;
            }
        }
        around
    }

    /// The project it is on `board`, when it is one or may become one.
    pub fn project(&self, board: &DomainState, here: &EnvId) -> Option<String> {
        let known = self.place.known(board, here) != Known::No;
        match self.place.scope(board, here) {
            TaskScope::Project { path } if known || self.in_git => Some(path),
            _ => None,
        }
    }
}

/// Whether `token` names a directory and not a project. A title may have a `/` in it, so between the
/// two only a directory that is there says that it is one.
pub fn is_path(token: &str) -> bool {
    let is_separator = |c: char| c == '/' || (cfg!(windows) && c == '\\');
    let first = token.split(is_separator).next();
    token.starts_with('~')
        || Path::new(token).is_absolute()
        || matches!(first, Some("." | ".."))
        || token.contains(is_separator) && Path::new(token).is_dir()
}

/// The directory `path` that a person named, from the root on, also when it is not there.
pub fn absolute(path: &str) -> String {
    let path = expand_home(path);
    let whole = std::path::absolute(&path);
    whole.map_or(path, |whole| whole.to_string_lossy().into_owned())
}
