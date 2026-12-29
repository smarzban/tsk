//! Headless CLI verbs, parser, router, presenter, host setup, and agent skill installation.

#[allow(unused_imports)]
pub(crate) use tsk_dispatch::{dispatch, git_base};
#[allow(unused_imports)]
pub(crate) use tsk_domain::{activity, age, context, device, domain, queue, scope, text, wrap};
#[allow(unused_imports)]
pub(crate) use tsk_store::{
    agents, backup, delivery, devices, fsperm, homes, net, process, repository, runner, signing,
    spool, store, update, worker_hub,
};
pub(crate) use tsk_transport as transport;

pub mod cli;
pub mod setup;
pub mod setup_agent;
#[cfg(all(test, unix))]
#[path = "../../../tests/support/stub.rs"]
pub(crate) mod test_stub;
