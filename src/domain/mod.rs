//! Task Domain: lifecycle invariants and commands.

mod after;
mod block;
mod due;
mod events;
mod index;
mod task;
mod thread;
pub(crate) mod time_serde;
mod undo;

pub(crate) use after::dedupe as dedupe_after;
pub use after::{parse_task_number, status_word};
pub use block::*;
pub use due::*;
pub use events::*;
pub use index::DomainIndex;
pub use task::*;
pub use thread::*;
pub use undo::*;
