//! Where a dispatched agent works.

use serde::{Deserialize, Serialize};

/// Whether an agent gets a worktree of its own or a branch in the project's own folder.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum CheckoutMode {
    #[default]
    Worktree,
    Branch,
}

impl CheckoutMode {
    pub const ALL: [Self; 2] = [Self::Worktree, Self::Branch];

    /// The mode that `config.toml` and the CLI spell `value`.
    pub fn parse(value: &str) -> Option<Self> {
        Self::ALL.into_iter().find(|mode| mode.name() == value)
    }

    pub fn name(self) -> &'static str {
        match self {
            Self::Worktree => "worktree",
            Self::Branch => "branch",
        }
    }
}
