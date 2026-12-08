// SPDX-License-Identifier: GPL-3.0-only

//! The Podman provider.
//!
//! Podman exposes the documented Docker-compatible Engine API from
//! `podman system service`, so the adapter is a distinct provider with its own
//! engine identity and capability view. It shares Docker's API version window
//! (1.24-1.41) because both answer the same documented protocol; only the engine
//! reported to the workbench differs. It is not an alias for Docker: a build can
//! register both.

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

/// The version window is the one documented for the Engine API and shared with
/// the Docker provider. The identities stay distinct so a workbench can select
/// the runtime it is actually talking to.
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

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn podman_keeps_its_identity_on_the_shared_version_window() {
        let podman = PodmanProvider::new();
        let docker = crate::docker::DockerProvider::new();
        assert_eq!(podman.engine(), ContainerEngine::Podman);
        assert_eq!(docker.engine(), ContainerEngine::Docker);
        assert_eq!(podman.capabilities(), docker.capabilities());
        assert!(ContainerEngine::Podman.uses_engine_api());
    }
}
