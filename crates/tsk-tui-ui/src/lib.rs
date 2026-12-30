//! Terminal board UI, capture screen types, renderers, input mapping, mouse routing, and save recovery.

#[allow(unused_imports)]
pub(crate) use tsk_dispatch::{dispatch, git_base};
#[allow(unused_imports)]
pub(crate) use tsk_domain::{activity, age, context, domain, placement, queue, scope, text, wrap};
#[allow(unused_imports)]
pub(crate) use tsk_store::{
    agents, backup, delivery, fsperm, net, process, spool, store, update, worker_hub,
};

pub mod capture;
pub mod linked_branches;
pub mod save_recovery;
pub mod ui;
