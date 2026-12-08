// SPDX-License-Identifier: GPL-3.0-only

//! Engine routing and the provider/connection contracts consumed by the
//! application.

use std::{collections::BTreeMap, fmt, sync::Arc};

use termera_domain::{CapabilityFuture, ConnectionId, Error, RequestContext};
use termera_security::SecretBytes;

use crate::{
    action::{Action, ActionOutcome, ActionPlan, AuditLog, Consent},
    exec::{ExecRequest, ExecSession},
    logs::{LogOptions, LogStream},
    operation::OperationSet,
    profile::{ContainerEngine, ContainerProfile},
    resource::{
        ContainerDetail, ContainerSummary, DeploymentSummary, ImageSummary, NamespaceSummary,
        NetworkSummary, PodSummary, ResourceMetrics, ResourceRef, ServiceSummary,
    },
    stream::StreamControl,
};

/// Create connections for one engine. A provider owns only framework state;
/// each connection is scoped to the owner from its successful `connect` request.
pub trait ContainerProvider: Send + Sync {
    fn engine(&self) -> ContainerEngine;

    /// The operations this provider implements. A caller must not offer an
    /// operation that is absent.
    fn capabilities(&self) -> OperationSet;

    /// Open a connection. `credential` is the already-resolved client key for a
    /// profile that requires mutual TLS, or `None`. Providers must not retain it
    /// after connecting.
    fn connect<'a>(
        &'a self,
        request: RequestContext<'a>,
        profile: &'a ContainerProfile,
        credential: Option<&'a SecretBytes>,
    ) -> CapabilityFuture<'a, Box<dyn ContainerConnection>>;
}

/// A live runtime or cluster session.
///
/// Every read is safe on a writable profile. Every mutation is described by an
/// [`ActionPlan`] and requires the operator's [`Consent`]; a read-only profile
/// refuses the plan before a request is sent. A connection binds to the owner
/// from its successful `connect` call and reports `not_found` for any other
/// owner.
pub trait ContainerConnection: Send + Sync {
    fn engine(&self) -> ContainerEngine;

    /// The profile this connection was opened from. An action plan is bound to
    /// it, so a consent captured on one connection cannot be applied on another
    /// that happens to see the same state.
    fn connection(&self) -> ConnectionId;

    fn capabilities(&self) -> OperationSet;

    /// The runtime or cluster version reported at connect, for diagnostics. It
    /// is not an acceptance claim about the version's behavior.
    fn version(&self) -> Option<&str> {
        None
    }

    /// The bounded action history of this connection.
    fn audit(&self) -> &AuditLog;

    fn containers<'a>(
        &'a self,
        request: RequestContext<'a>,
    ) -> CapabilityFuture<'a, Vec<ContainerSummary>>;

    /// Inspect one container. A connection that does not implement it does not
    /// advertise `containers.inspect`.
    fn inspect<'a>(
        &'a self,
        request: RequestContext<'a>,
        target: &'a ResourceRef,
    ) -> CapabilityFuture<'a, ContainerDetail>;

    fn images<'a>(&'a self, request: RequestContext<'a>)
    -> CapabilityFuture<'a, Vec<ImageSummary>>;

    fn networks<'a>(
        &'a self,
        request: RequestContext<'a>,
    ) -> CapabilityFuture<'a, Vec<NetworkSummary>>;

    fn namespaces<'a>(
        &'a self,
        request: RequestContext<'a>,
    ) -> CapabilityFuture<'a, Vec<NamespaceSummary>>;

    fn pods<'a>(
        &'a self,
        request: RequestContext<'a>,
        namespace: &'a str,
    ) -> CapabilityFuture<'a, Vec<PodSummary>>;

    fn deployments<'a>(
        &'a self,
        request: RequestContext<'a>,
        namespace: &'a str,
    ) -> CapabilityFuture<'a, Vec<DeploymentSummary>>;

    fn services<'a>(
        &'a self,
        request: RequestContext<'a>,
        namespace: &'a str,
    ) -> CapabilityFuture<'a, Vec<ServiceSummary>>;

    fn metrics<'a>(
        &'a self,
        request: RequestContext<'a>,
        target: &'a ResourceRef,
    ) -> CapabilityFuture<'a, ResourceMetrics>;

    /// Start a bounded log stream. The caller keeps the `control` token; the
    /// stream stops when it is cancelled, when the deadline passes, or when the
    /// returned stream is dropped.
    fn logs<'a>(
        &'a self,
        request: RequestContext<'a>,
        target: &'a ResourceRef,
        options: LogOptions,
        control: &'a StreamControl,
    ) -> CapabilityFuture<'a, LogStream>;

    /// Start an interactive session with bounded input and output.
    fn exec<'a>(
        &'a self,
        request: RequestContext<'a>,
        target: &'a ResourceRef,
        exec: ExecRequest,
        control: &'a StreamControl,
    ) -> CapabilityFuture<'a, ExecSession>;

    /// Capture the operating preview of a mutation without changing anything.
    fn plan<'a>(
        &'a self,
        request: RequestContext<'a>,
        action: &'a Action,
    ) -> CapabilityFuture<'a, ActionPlan>;

    /// Apply a confirmed plan. A consent that does not match the plan, or a plan
    /// whose preview no longer describes the object, is refused.
    fn apply<'a>(
        &'a self,
        request: RequestContext<'a>,
        plan: &'a ActionPlan,
        consent: Consent,
    ) -> CapabilityFuture<'a, ActionOutcome>;

    /// Release the session. After a successful close, later calls return
    /// `unavailable`.
    fn close<'a>(&'a self, request: RequestContext<'a>) -> CapabilityFuture<'a, ()>;
}

/// Engine-to-provider routing. Registration is explicit so a build only exposes
/// adapters it actually links.
#[derive(Default)]
pub struct ContainerProviders {
    providers: BTreeMap<ContainerEngine, Arc<dyn ContainerProvider>>,
}

impl ContainerProviders {
    pub fn new() -> Self {
        Self::default()
    }

    pub fn register(&mut self, provider: Arc<dyn ContainerProvider>) -> Result<(), Error> {
        let engine = provider.engine();
        if self.providers.contains_key(&engine) {
            return Err(Error::Conflict);
        }
        self.providers.insert(engine, provider);
        Ok(())
    }

    pub fn provider(&self, engine: ContainerEngine) -> Result<Arc<dyn ContainerProvider>, Error> {
        self.providers
            .get(&engine)
            .cloned()
            .ok_or(Error::Unsupported)
    }

    /// The engines this build advertises, in a stable order.
    pub fn engines(&self) -> Vec<ContainerEngine> {
        self.providers.keys().copied().collect()
    }

    pub fn is_empty(&self) -> bool {
        self.providers.is_empty()
    }
}

impl fmt::Debug for ContainerProviders {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter
            .debug_struct("ContainerProviders")
            .field("engines", &self.engines())
            .finish()
    }
}

/// Refuse an operation the connection does not implement or the profile does
/// not permit, before a request is sent. A read-only profile refuses mutations
/// and interactive sessions; the access check runs first so the caller sees
/// `permission_denied` rather than a capability gap.
pub(crate) fn check_operation(
    capabilities: OperationSet,
    read_only: bool,
    operation: crate::Operation,
) -> Result<(), Error> {
    if read_only && operation.requires_write_access() {
        return Err(Error::PermissionDenied);
    }
    if !capabilities.contains(operation) {
        return Err(Error::Unsupported);
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{operation::Operation, profile::ContainerEndpoint};
    use std::sync::atomic::{AtomicBool, Ordering};
    use termera_domain::ConnectionId;

    struct DummyProvider {
        engine: ContainerEngine,
        connected: AtomicBool,
    }

    impl ContainerProvider for DummyProvider {
        fn engine(&self) -> ContainerEngine {
            self.engine
        }

        fn capabilities(&self) -> OperationSet {
            OperationSet::READ_ONLY
        }

        fn connect<'a>(
            &'a self,
            request: RequestContext<'a>,
            _profile: &'a ContainerProfile,
            _credential: Option<&'a SecretBytes>,
        ) -> CapabilityFuture<'a, Box<dyn ContainerConnection>> {
            Box::pin(async move {
                request.check()?;
                self.connected.store(true, Ordering::Release);
                Err(Error::Unsupported)
            })
        }
    }

    fn profile(engine: ContainerEngine) -> ContainerProfile {
        ContainerProfile::new(
            ConnectionId::new(3).unwrap(),
            "Fixture",
            engine,
            ContainerEndpoint::unix(std::env::temp_dir().join("docker.sock")).unwrap(),
        )
        .unwrap()
    }

    #[test]
    fn the_registry_routes_by_engine_and_rejects_duplicates() {
        let docker: Arc<dyn ContainerProvider> = Arc::new(DummyProvider {
            engine: ContainerEngine::Docker,
            connected: AtomicBool::new(false),
        });
        let podman: Arc<dyn ContainerProvider> = Arc::new(DummyProvider {
            engine: ContainerEngine::Podman,
            connected: AtomicBool::new(false),
        });
        let mut providers = ContainerProviders::new();
        assert!(providers.is_empty());
        providers.register(docker).unwrap();
        providers.register(podman).unwrap();
        assert_eq!(
            providers.engines(),
            vec![ContainerEngine::Docker, ContainerEngine::Podman]
        );
        assert!(providers.provider(ContainerEngine::Docker).is_ok());
        assert_eq!(
            providers.provider(ContainerEngine::Kubernetes).err(),
            Some(Error::Unsupported)
        );
        assert_eq!(
            providers
                .register(Arc::new(DummyProvider {
                    engine: ContainerEngine::Docker,
                    connected: AtomicBool::new(false),
                }))
                .err(),
            Some(Error::Conflict)
        );
        assert!(!providers.is_empty());
        assert!(format!("{providers:?}").contains("Docker"));
        assert_eq!(
            profile(ContainerEngine::Docker).engine(),
            ContainerEngine::Docker
        );
    }

    #[test]
    fn capability_and_access_checks_precede_dispatch() {
        let capabilities = OperationSet::READ_ONLY.insert(Operation::StopContainer);
        assert!(check_operation(capabilities, false, Operation::ListContainers).is_ok());
        assert_eq!(
            check_operation(capabilities, false, Operation::RemoveImage),
            Err(Error::Unsupported)
        );
        assert_eq!(
            check_operation(capabilities, true, Operation::StopContainer),
            Err(Error::PermissionDenied)
        );
        assert_eq!(
            check_operation(capabilities.insert(Operation::Exec), true, Operation::Exec),
            Err(Error::PermissionDenied)
        );
        assert!(check_operation(capabilities, true, Operation::Logs).is_ok());
    }
}
