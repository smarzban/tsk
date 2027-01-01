//! Dispatch unit tests split by domain concern.

mod claim;
mod cleanup;
mod exec;
mod herdr_restart;
#[cfg(unix)]
mod in_place;
mod kit;
mod launch;
mod names;
mod pr;
mod profiles;
mod record;
mod relaunch;
mod replies;
mod review;
mod rex;
#[cfg(unix)]
mod runner;
mod windows;
mod worker_hub;

#[cfg(unix)]
pub(super) use self::kit::profiles;
#[cfg(unix)]
pub(super) use self::rex::{rex_reports, rex_stub};
