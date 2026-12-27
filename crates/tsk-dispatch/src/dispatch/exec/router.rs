//! Which machine carries out an operation.

use std::collections::BTreeMap;
use std::sync::Arc;

use crate::domain::EnvId;

use super::super::{DispatchHost, HostKind};
use super::approve::Approver;
use super::link::{Connector, Links};
use super::{EnvironmentExecutor, LocalExecutor, RemoteExecutor};

/// The way to every machine a board's dispatches run on. Clones share the open links. The
/// default one knows this machine only.
#[derive(Clone, Default)]
pub struct ExecutionRouter {
    links: Option<Arc<Links>>,
    approver: Option<Arc<dyn Approver>>,
    /// Never wait for a link to open, nor long for an answer.
    at_once: bool,
}

impl std::fmt::Debug for ExecutionRouter {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter
            .debug_struct("ExecutionRouter")
            .field("links", &self.links.is_some())
            .field("at_once", &self.at_once)
            .finish()
    }
}

impl ExecutionRouter {
    /// Reach other machines through `connector`, with what `approver` has the owner's word for.
    pub fn through(connector: impl Connector, approver: impl Approver) -> Self {
        Self {
            links: Some(Arc::new(Links::new(connector))),
            approver: Some(Arc::new(approver)),
            at_once: false,
        }
    }

    /// The same links, for the board's event loop: a machine without an open link counts as out
    /// of reach, and one is opened for the next time.
    pub fn at_once(self) -> Self {
        Self {
            at_once: true,
            ..self
        }
    }

    /// The same links, for a thread that may wait.
    pub fn waiting(self) -> Self {
        Self {
            at_once: false,
            ..self
        }
    }

    pub(super) fn links(&self) -> Option<(&Arc<Links>, bool)> {
        self.links.as_ref().map(|links| (links, !self.at_once))
    }

    pub(super) fn approver(&self) -> Option<&dyn Approver> {
        self.approver.as_deref()
    }

    /// Which machines something was asked of since the last call, and whether they answered. One
    /// without an open link says nothing here until opening it succeeded or failed.
    pub fn take_reached(&self) -> BTreeMap<EnvId, bool> {
        let links = self.links.as_ref();
        links.map(|links| links.take_reached()).unwrap_or_default()
    }

    /// The machine `env`.
    pub fn remote(&self, env: &EnvId) -> RemoteExecutor {
        RemoteExecutor::new(self.clone(), env.clone())
    }

    /// The machine `env`, or this one, which works through `host` as `kind`.
    pub fn on<'h, H: DispatchHost>(
        &self,
        env: Option<&EnvId>,
        host: &'h mut H,
        kind: HostKind,
    ) -> Box<dyn EnvironmentExecutor + 'h> {
        match env {
            Some(env) => Box::new(self.remote(env)),
            None => Box::new(LocalExecutor::new(host, kind)),
        }
    }
}
