//! Task Domain: lifecycle invariants and commands.

mod after;
mod artifact;
mod block;
mod changes;
mod due;
mod env;
mod events;
mod handle;
mod import;
mod index;
mod made;
mod origin;
mod project;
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
pub use changes::{ChangeSet, ProjectChange};
pub use due::*;
pub(crate) use env::{is_absolute_somewhere, is_windows_absolute};
pub use env::{Admission, EnvId, EnvRecord, InvalidEnvId, OperationId};
pub use events::*;
pub use handle::{find_by_handle, local_handle, HandleError};
pub use import::ImportedTask;
pub use index::DomainIndex;
pub use made::Made;
pub use origin::RepositoryOrigin;
pub use project::{Checkout, ProjectOrigin, ProjectRecord};
pub use task::*;
pub use thread::*;
pub use undo::*;
