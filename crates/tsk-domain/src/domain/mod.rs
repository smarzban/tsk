//! Task Domain: lifecycle invariants and commands.

mod after;
mod approval;
mod artifact;
mod block;
mod checkout;
mod due;
mod env;
mod events;
mod handle;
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
pub use approval::{
    ApprovedAction, Brief, LaunchManifest, MergeWay, SignedManifest, BRANCH_ELSEWHERE,
    MANIFEST_VERSION,
};
pub use artifact::{
    is_http_url, validate_label, validate_target, Artifact, ArtifactDraft, ArtifactError,
};
pub use block::*;
pub use checkout::CheckoutMode;
pub use due::*;
pub(crate) use env::{is_absolute_somewhere, is_windows_absolute};
pub use env::{Admission, AppliedChange, EnvId, EnvRecord, InvalidEnvId, OperationId, Present};
pub use events::*;
pub use handle::{find_by_handle, local_handle, Handle, HandleError, HandleNames, TaskName};
pub use index::DomainIndex;
pub use made::{Made, ProjectChange};
pub use origin::RepositoryOrigin;
pub use project::{Checkout, ProjectOrigin, ProjectRecord};
pub use task::*;
pub use thread::*;
pub use undo::*;
