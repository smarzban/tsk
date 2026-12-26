//! What a board remembers of a project beside its tasks: where it is on each machine, what it is
//! a clone of, and how it shows.

use std::collections::BTreeMap;

use serde::{Deserialize, Deserializer, Serialize};

use super::{EnvId, RepositoryOrigin};
use crate::scope::{paths_equivalent, remote_project_key};

/// One per-project record, keyed by the project's scope path. Lazy: a project appears in the map
/// only while its record carries something; the set of projects the board shows is still derived
/// from tasks.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ProjectRecord {
    pub archived: bool,
    /// The project's display name, shown instead of its folder name. Absent before v7,
    /// and left out of the document while unset.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub title: Option<String>,
    /// Where the project is checked out on each other environment, never an empty list. The
    /// first one is where its tasks run there.
    #[serde(
        default,
        skip_serializing_if = "BTreeMap::is_empty",
        deserialize_with = "read_checkouts"
    )]
    pub checkouts: BTreeMap<EnvId, Vec<Checkout>>,
    /// Where else it is on the board's own machine: every checkout there of a project whose key
    /// is no path of this machine, and those beside the key of one whose key is.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub local_checkouts: Vec<Checkout>,
    /// What its repository is a clone of, so a checkout elsewhere can be told to be one of it.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub origin: Option<ProjectOrigin>,
    /// The environment its tasks run on when they name none; `None` is the board's own machine.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub default_env: Option<EnvId>,
}

/// One directory a project is checked out in: an absolute path on its machine. Empty in the copy
/// another machine gets, which may know that there is one but not where.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Checkout {
    pub path: String,
}

impl Checkout {
    pub(super) fn at(path: &str) -> Self {
        Self { path: path.into() }
    }
}

/// The repository a project is a clone of.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ProjectOrigin {
    pub repository: RepositoryOrigin,
    /// A person said so, for a clone whose own address says something else (an ssh host alias).
    /// What a clone says never replaces it.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub by_hand: bool,
}

/// Store v9 kept one path for each machine.
fn read_checkouts<'de, D: Deserializer<'de>>(
    from: D,
) -> Result<BTreeMap<EnvId, Vec<Checkout>>, D::Error> {
    #[derive(Deserialize)]
    #[serde(untagged)]
    enum There {
        One(String),
        All(Vec<Checkout>),
    }
    let read = BTreeMap::<EnvId, There>::deserialize(from)?;
    Ok(read
        .into_iter()
        .map(|(env, there)| match there {
            There::One(path) => (env, vec![Checkout { path }]),
            There::All(all) => (env, all),
        })
        .filter(|(_, all)| !all.is_empty())
        .collect())
}

impl ProjectRecord {
    /// A record carrying nothing is dropped from the map. One with a checkout, an origin or a
    /// default environment stays with no task left: nothing else remembers them.
    pub(super) fn is_empty(&self) -> bool {
        !self.archived
            && self.title.is_none()
            && self.checkouts.is_empty()
            && self.local_checkouts.is_empty()
            && self.origin.is_none()
            && self.default_env.is_none()
    }

    /// Make `path` the checkout its tasks use on `env`. A known one only moves to the front. A new
    /// one takes the place of `replaces`, the first one its writer saw: any other that is there by
    /// now is another writer's.
    fn set_checkout(&mut self, env: &EnvId, path: &str, replaces: Option<&str>) {
        let there = self.checkouts.entry(env.clone()).or_default();
        let at = |wanted: &str| {
            there
                .iter()
                .position(|known| same_place(Some(env), &known.path, wanted))
        };
        if let Some(old) = at(path).or_else(|| at(replaces?)) {
            there.remove(old);
        }
        there.insert(0, Checkout::at(path));
    }

    /// Note another checkout on `env`, `None` being the board's own machine.
    fn add_checkout(&mut self, env: Option<&EnvId>, path: &str) {
        let there = match env {
            Some(env) => self.checkouts.entry(env.clone()).or_default(),
            None => &mut self.local_checkouts,
        };
        if !there.iter().any(|known| same_place(env, &known.path, path)) {
            there.push(Checkout::at(path));
        }
    }

    fn set_origin(&mut self, origin: &ProjectOrigin) {
        let kept = self.origin.as_ref().is_some_and(|known| known.by_hand);
        if origin.by_hand || !kept {
            self.origin = Some(origin.clone());
        }
    }

    /// Whether it is checked out at `path` on `env`, `None` being the board's own machine.
    pub(super) fn is_at(&self, env: Option<&EnvId>, path: &str) -> bool {
        let there = match env {
            Some(env) => self.checkouts.get(env).map_or(&[][..], Vec::as_slice),
            None => &self.local_checkouts,
        };
        there.iter().any(|known| same_place(env, &known.path, path))
    }
}

/// Whether two paths of one machine are the same directory. Only the board's own can be asked;
/// on any other they are, but for separators at the end, when their text is.
fn same_place(env: Option<&EnvId>, a: &str, b: &str) -> bool {
    match env {
        Some(env) => {
            let key = remote_project_key(env, a);
            key.is_some() && key == remote_project_key(env, b)
        }
        None => paths_equivalent(a, b),
    }
}

/// This process's not-yet-saved change to one project record, field by field. A field
/// left alone was not touched here, so the merge keeps whatever the disk holds for it.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub(super) struct ProjectIntent {
    pub(super) archived: Option<bool>,
    pub(super) title: Option<Option<String>>,
    /// In the order they were made, so two writers registering checkouts both keep theirs.
    pub(super) checkouts: Vec<CheckoutChange>,
    pub(super) origin: Option<ProjectOrigin>,
    pub(super) default_env: Option<EnvId>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub(super) enum CheckoutChange {
    /// [`ProjectRecord::set_checkout`].
    Set {
        env: EnvId,
        path: String,
        replaces: Option<String>,
    },
    /// [`ProjectRecord::add_checkout`].
    Add(Option<EnvId>, String),
}

impl CheckoutChange {
    pub(super) fn apply(&self, record: &mut ProjectRecord) {
        match self {
            Self::Set {
                env,
                path,
                replaces,
            } => record.set_checkout(env, path, replaces.as_deref()),
            Self::Add(env, path) => record.add_checkout(env.as_ref(), path),
        }
    }
}

impl ProjectIntent {
    /// Make the change again on the record another writer may have saved meanwhile.
    pub(super) fn apply(&self, record: &mut ProjectRecord) {
        if let Some(archived) = self.archived {
            record.archived = archived;
        }
        if let Some(title) = &self.title {
            record.title.clone_from(title);
        }
        for change in &self.checkouts {
            change.apply(record);
        }
        if let Some(origin) = &self.origin {
            record.set_origin(origin);
        }
        if self.default_env.is_some() {
            record.default_env.clone_from(&self.default_env);
        }
    }
}
