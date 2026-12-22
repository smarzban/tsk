//! Task Domain: lifecycle invariants and commands.

mod after;
mod artifact;
mod block;
mod due;
mod events;
mod index;
mod task;
mod thread;
pub mod time_serde;
mod undo;

pub use after::dedupe as dedupe_after;
pub use after::{parse_task_number, status_word};
pub use artifact::{
    is_http_url, validate_label, validate_target, Artifact, ArtifactDraft, ArtifactError,
};
pub use block::*;
pub use due::*;
pub use events::*;
pub use index::DomainIndex;
pub use task::*;
pub use thread::*;
pub use undo::*;
