// SPDX-License-Identifier: GPL-3.0-only

//! The Podman provider.
//!
//! Podman exposes the documented Docker-compatible Engine API from
//! `podman system service`, so the adapter is a distinct provider that speaks
//! the same request protocol with its own engine identity, capability view, and
//! documented version policy. It is not an alias for Docker: a build can
//! register both, and each reports `podman` or `docker` to the workbench.

use termera_domain::{CapabilityFuture, Error, RequestContext};
use termera_security::SecretBytes;

use crate::{
    docker::DockerProvider,
    operation::OperationSet,
    profile::{ContainerEngine, ContainerProfile},
    provider::{ContainerConnection, ContainerProvider},
};

/// The Podman provider.
pub struct PodmanProvider {
    inner: DockerProvider,
}

impl PodmanProvider {
    pub fn new() -> Self {
        Self {
            inner: DockerProvider::podman(),
        }
    }
}

impl Default for PodmanProvider {
    fn default() -> Self {
        Self::new()
    }
}

impl ContainerProvider for PodmanProvider {
    fn engine(&self) -> ContainerEngine {
        ContainerEngine::Podman
    }

    fn capabilities(&self) -> OperationSet {
        self.inner.capabilities()
    }

    fn connect<'a>(
        &'a self,
        request: RequestContext<'a>,
        profile: &'a ContainerProfile,
        credential: Option<&'a SecretBytes>,
    ) -> CapabilityFuture<'a, Box<dyn ContainerConnection>> {
        Box::pin(async move {
            if profile.engine() != ContainerEngine::Podman {
                return Err(Error::InvalidInput);
            }
            self.inner.connect(request, profile, credential).await
        })
    }
}
