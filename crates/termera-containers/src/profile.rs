// SPDX-License-Identifier: GPL-3.0-only

//! Validated infrastructure connection metadata and credential references.

use std::{
    fmt,
    num::NonZeroU16,
    path::{Path, PathBuf},
};

use termera_domain::{ConnectionId, Error, Owner, SecretRef};
use termera_security::{SecretBytes, SecretStore};

use crate::validate;

/// Maximum bytes in a display name, kubeconfig context, or image reference.
pub const MAX_LABEL_BYTES: usize = 256;
pub const MAX_HOST_BYTES: usize = 253;
pub const MAX_PATH_BYTES: usize = 4096;

/// The container runtimes and orchestrators this framework can address.
///
/// `Docker` and `Podman` share the Docker-compatible Engine API but remain
/// distinct engines: they differ in supported operations, socket discovery, and
/// version policy. `Containerd` and `Wslc` reserve stable profile values for
/// their independent adapters, which are not part of this increment.
#[derive(Clone, Copy, Debug, Eq, Hash, Ord, PartialEq, PartialOrd)]
#[non_exhaustive]
pub enum ContainerEngine {
    Docker,
    Podman,
    Containerd,
    Wslc,
    Kubernetes,
}

impl ContainerEngine {
    pub const fn name(self) -> &'static str {
        match self {
            Self::Docker => "docker",
            Self::Podman => "podman",
            Self::Containerd => "containerd",
            Self::Wslc => "wslc",
            Self::Kubernetes => "kubernetes",
        }
    }

    /// Whether the engine speaks the Docker-compatible Engine API.
    pub const fn uses_engine_api(self) -> bool {
        matches!(self, Self::Docker | Self::Podman)
    }

    /// Whether this build registers an adapter for the engine.
    pub const fn is_implemented(self) -> bool {
        matches!(self, Self::Docker | Self::Podman | Self::Kubernetes)
    }
}

impl fmt::Display for ContainerEngine {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter.write_str(self.name())
    }
}

/// Transport protection for a network runtime endpoint. There is no silent
/// fallback: choose [`ContainerTls::Disabled`] explicitly for a clear-text
/// development daemon.
#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
#[non_exhaustive]
pub enum ContainerTls {
    Disabled,
    #[default]
    Required,
}

/// How a connection reaches the runtime or cluster.
#[derive(Clone, Debug, Eq, PartialEq)]
#[non_exhaustive]
pub enum ContainerEndpoint {
    /// A local or forwarded Unix domain socket, such as `/var/run/docker.sock`.
    /// An SSH port forward can expose a remote socket as a local path.
    UnixSocket { path: PathBuf },
    /// A TCP endpoint, typically a forwarded local port or a TLS-protected
    /// daemon. An SSH tunnel is an application-level forward to `127.0.0.1`.
    Tcp {
        host: String,
        port: NonZeroU16,
        tls: ContainerTls,
    },
    /// A kubeconfig file plus an optional context and default namespace. The
    /// cluster address and its credentials come from the kubeconfig.
    Kubeconfig {
        path: PathBuf,
        context: Option<String>,
        namespace: Option<String>,
    },
}

impl ContainerEndpoint {
    pub fn unix(path: impl Into<PathBuf>) -> Result<Self, Error> {
        let path = path.into();
        if !validate::valid_absolute_path(&path) {
            return Err(Error::InvalidInput);
        }
        Ok(Self::UnixSocket { path })
    }

    pub fn tcp(
        host: impl Into<String>,
        port: NonZeroU16,
        tls: ContainerTls,
    ) -> Result<Self, Error> {
        let host = host.into();
        if !validate::valid_host(&host) {
            return Err(Error::InvalidInput);
        }
        Ok(Self::Tcp { host, port, tls })
    }

    pub fn kubeconfig(path: impl Into<PathBuf>) -> Result<Self, Error> {
        let path = path.into();
        if !validate::valid_absolute_path(&path) {
            return Err(Error::InvalidInput);
        }
        Ok(Self::Kubeconfig {
            path,
            context: None,
            namespace: None,
        })
    }

    /// Select a kubeconfig context instead of the file's `current-context`.
    pub fn with_context(mut self, context: impl Into<String>) -> Result<Self, Error> {
        let context = context.into();
        match &mut self {
            Self::Kubeconfig {
                context: selected, ..
            } => {
                if !validate::valid_label(&context) {
                    return Err(Error::InvalidInput);
                }
                *selected = Some(context);
                Ok(self)
            }
            _ => Err(Error::Unsupported),
        }
    }

    /// Set the default namespace for resource listings and actions.
    pub fn with_namespace(mut self, namespace: impl Into<String>) -> Result<Self, Error> {
        let namespace = namespace.into();
        match &mut self {
            Self::Kubeconfig {
                namespace: selected,
                ..
            } => {
                if !validate::valid_dns_label(&namespace) {
                    return Err(Error::InvalidInput);
                }
                *selected = Some(namespace);
                Ok(self)
            }
            _ => Err(Error::Unsupported),
        }
    }

    /// The socket path of a Unix endpoint.
    pub fn socket_path(&self) -> Option<&Path> {
        match self {
            Self::UnixSocket { path } => Some(path.as_path()),
            _ => None,
        }
    }

    /// The kubeconfig path of a cluster endpoint.
    pub fn kubeconfig_path(&self) -> Option<&Path> {
        match self {
            Self::Kubeconfig { path, .. } => Some(path.as_path()),
            _ => None,
        }
    }

    /// The selected kubeconfig context, if the caller pinned one.
    pub fn context(&self) -> Option<&str> {
        match self {
            Self::Kubeconfig { context, .. } => context.as_deref(),
            _ => None,
        }
    }

    /// The default namespace for a cluster endpoint.
    pub fn namespace(&self) -> Option<&str> {
        match self {
            Self::Kubeconfig { namespace, .. } => namespace.as_deref(),
            _ => None,
        }
    }

    /// TLS protection of a TCP endpoint.
    pub fn tls(&self) -> Option<ContainerTls> {
        match self {
            Self::Tcp { tls, .. } => Some(*tls),
            _ => None,
        }
    }

    pub const fn is_kubeconfig(&self) -> bool {
        matches!(self, Self::Kubeconfig { .. })
    }
}

/// How a kubeconfig file is trusted.
///
/// The defaults are the safe ones: the file must not be readable or writable by
/// group or others, and a cluster that disables certificate verification is
/// refused. A caller that accepts those risks must say so explicitly.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct KubeconfigPolicy {
    require_private_file: bool,
    allow_insecure_server: bool,
}

impl KubeconfigPolicy {
    pub const fn strict() -> Self {
        Self {
            require_private_file: true,
            allow_insecure_server: false,
        }
    }

    pub const fn permissive() -> Self {
        Self {
            require_private_file: false,
            allow_insecure_server: true,
        }
    }

    pub const fn require_private_file(self) -> bool {
        self.require_private_file
    }

    pub const fn allow_insecure_server(self) -> bool {
        self.allow_insecure_server
    }

    pub const fn with_private_file_required(mut self, required: bool) -> Self {
        self.require_private_file = required;
        self
    }

    pub const fn with_insecure_server_allowed(mut self, allowed: bool) -> Self {
        self.allow_insecure_server = allowed;
        self
    }
}

impl Default for KubeconfigPolicy {
    fn default() -> Self {
        Self::strict()
    }
}

/// Whether a connection may mutate infrastructure. Lists the difference the
/// provider reports through [`OperationSet`](crate::OperationSet), and the
/// adapter enforces it before any request is sent.
#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
#[non_exhaustive]
pub enum AccessPolicy {
    #[default]
    ReadWrite,
    ReadOnly,
}

impl AccessPolicy {
    pub const fn read_only(self) -> bool {
        matches!(self, Self::ReadOnly)
    }
}

/// A saved infrastructure endpoint. It stores routing metadata and, for a
/// TLS-protected database-style daemon, an opaque reference to the client key.
/// Secret material is resolved only when a connection opens.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct ContainerProfile {
    id: ConnectionId,
    name: String,
    engine: ContainerEngine,
    endpoint: ContainerEndpoint,
    access: AccessPolicy,
    client_certificate: Option<PathBuf>,
    client_key: Option<SecretRef>,
    tls_root: Option<PathBuf>,
    kubeconfig: KubeconfigPolicy,
}

impl ContainerProfile {
    /// Build a profile and reject an endpoint that the engine cannot address.
    pub fn new(
        id: ConnectionId,
        name: impl Into<String>,
        engine: ContainerEngine,
        endpoint: ContainerEndpoint,
    ) -> Result<Self, Error> {
        let name = name.into();
        if !validate::valid_label(&name) {
            return Err(Error::InvalidInput);
        }
        match engine {
            ContainerEngine::Docker | ContainerEngine::Podman | ContainerEngine::Containerd => {
                if endpoint.is_kubeconfig() {
                    return Err(Error::InvalidInput);
                }
            }
            ContainerEngine::Kubernetes => {
                if !endpoint.is_kubeconfig() {
                    return Err(Error::InvalidInput);
                }
            }
            // WSLC is a Windows named-pipe endpoint. The profile model has no
            // secure way to express it yet, so it is refused instead of being
            // approximated by a Unix socket.
            ContainerEngine::Wslc => return Err(Error::Unsupported),
        }
        Ok(Self {
            id,
            name,
            engine,
            endpoint,
            access: AccessPolicy::ReadWrite,
            client_certificate: None,
            client_key: None,
            tls_root: None,
            kubeconfig: KubeconfigPolicy::strict(),
        })
    }

    pub const fn with_access(mut self, access: AccessPolicy) -> Self {
        self.access = access;
        self
    }

    /// Trust an additional certificate authority for a TLS-protected TCP
    /// endpoint. The file is read when the connection opens.
    pub fn with_tls_root(mut self, path: impl Into<PathBuf>) -> Result<Self, Error> {
        let path = path.into();
        if !matches!(self.endpoint, ContainerEndpoint::Tcp { .. }) {
            return Err(Error::InvalidInput);
        }
        if self.endpoint.tls() == Some(ContainerTls::Disabled) {
            return Err(Error::InvalidInput);
        }
        if !validate::valid_absolute_path(&path) {
            return Err(Error::InvalidInput);
        }
        self.tls_root = Some(path);
        Ok(self)
    }

    /// Authenticate with a client certificate. The certificate is a public PEM
    /// file; the private key stays in the owner-scoped secret store and reaches
    /// the adapter only for the connection attempt.
    pub fn with_client_certificate(
        mut self,
        certificate: impl Into<PathBuf>,
        key: SecretRef,
    ) -> Result<Self, Error> {
        let certificate = certificate.into();
        if !matches!(self.endpoint, ContainerEndpoint::Tcp { .. }) {
            return Err(Error::InvalidInput);
        }
        if self.endpoint.tls() == Some(ContainerTls::Disabled) {
            return Err(Error::InvalidInput);
        }
        if !validate::valid_absolute_path(&certificate) {
            return Err(Error::InvalidInput);
        }
        self.client_certificate = Some(certificate);
        self.client_key = Some(key);
        Ok(self)
    }

    /// Select the kubeconfig trust policy. Only a cluster profile has one.
    pub fn with_kubeconfig_policy(mut self, policy: KubeconfigPolicy) -> Result<Self, Error> {
        if self.engine != ContainerEngine::Kubernetes {
            return Err(Error::InvalidInput);
        }
        self.kubeconfig = policy;
        Ok(self)
    }

    pub const fn id(&self) -> ConnectionId {
        self.id
    }

    pub fn name(&self) -> &str {
        &self.name
    }

    pub const fn engine(&self) -> ContainerEngine {
        self.engine
    }

    pub fn endpoint(&self) -> &ContainerEndpoint {
        &self.endpoint
    }

    pub const fn access(&self) -> AccessPolicy {
        self.access
    }

    pub const fn read_only(&self) -> bool {
        self.access.read_only()
    }

    pub fn tls_root(&self) -> Option<&Path> {
        self.tls_root.as_deref()
    }

    pub fn client_certificate(&self) -> Option<&Path> {
        self.client_certificate.as_deref()
    }

    pub const fn client_key(&self) -> Option<SecretRef> {
        self.client_key
    }

    pub const fn kubeconfig_policy(&self) -> KubeconfigPolicy {
        self.kubeconfig
    }
}

/// Resolve the profile's client key through an owner-scoped secret store.
///
/// `SecretStore::read` is blocking. Run this on an application-owned blocking
/// worker, not on the async executor. The returned bytes are only for the
/// adapter that opens the connection; do not log or persist them.
pub fn resolve_credential(
    store: &dyn SecretStore,
    owner: Owner,
    profile: &ContainerProfile,
) -> Result<Option<SecretBytes>, Error> {
    let Some(reference) = profile.client_key() else {
        return Ok(None);
    };
    store.read(owner, reference).map(Some)
}

#[cfg(test)]
mod tests {
    use super::*;
    use termera_domain::{TenantId, UserId};

    fn owner() -> Owner {
        Owner {
            tenant_id: TenantId::new(1).unwrap(),
            user_id: UserId::new(2).unwrap(),
        }
    }

    fn id() -> ConnectionId {
        ConnectionId::new(9).unwrap()
    }

    /// An absolute path on every supported platform.
    fn absolute(name: &str) -> PathBuf {
        std::env::temp_dir().join(name)
    }

    fn reference() -> SecretRef {
        SecretRef::new(7).unwrap()
    }

    fn port() -> NonZeroU16 {
        NonZeroU16::new(2376).unwrap()
    }

    struct FixtureStore;

    impl SecretStore for FixtureStore {
        fn read(&self, owner: Owner, reference: SecretRef) -> Result<SecretBytes, Error> {
            if owner == self::owner() && reference == self::reference() {
                SecretBytes::new(b"fixture-key".to_vec())
            } else {
                Err(Error::NotFound)
            }
        }

        fn write(
            &self,
            _owner: Owner,
            _reference: SecretRef,
            _secret: &SecretBytes,
        ) -> Result<(), Error> {
            Err(Error::Unsupported)
        }

        fn delete(&self, _owner: Owner, _reference: SecretRef) -> Result<(), Error> {
            Err(Error::Unsupported)
        }
    }

    #[test]
    fn runtime_profiles_require_a_socket_or_tcp_endpoint() {
        let docker = ContainerProfile::new(
            id(),
            "Local Docker",
            ContainerEngine::Docker,
            ContainerEndpoint::unix(absolute("docker.sock")).unwrap(),
        )
        .unwrap();
        assert_eq!(docker.engine(), ContainerEngine::Docker);
        assert_eq!(
            docker.endpoint().socket_path(),
            Some(absolute("docker.sock").as_path())
        );
        assert_eq!(docker.access(), AccessPolicy::ReadWrite);
        assert_eq!(docker.kubeconfig_policy(), KubeconfigPolicy::strict());

        let readonly = docker.clone().with_access(AccessPolicy::ReadOnly);
        assert!(readonly.read_only());

        assert_eq!(
            ContainerEndpoint::unix("docker.sock"),
            Err(Error::InvalidInput)
        );
        assert_eq!(
            ContainerProfile::new(
                id(),
                "   ",
                ContainerEngine::Docker,
                ContainerEndpoint::unix(absolute("docker.sock")).unwrap()
            )
            .err(),
            Some(Error::InvalidInput)
        );
        assert_eq!(
            ContainerProfile::new(
                id(),
                "Wrong endpoint",
                ContainerEngine::Docker,
                ContainerEndpoint::kubeconfig("/home/user/.kube/config").unwrap()
            )
            .err(),
            Some(Error::InvalidInput)
        );
    }

    #[test]
    fn tcp_profiles_default_to_tls_and_take_optional_trust() {
        let tcp = ContainerEndpoint::tcp("docker.example", port(), ContainerTls::Required).unwrap();
        assert_eq!(tcp.tls(), Some(ContainerTls::Required));
        assert_eq!(
            ContainerEndpoint::tcp("user@host", port(), ContainerTls::Required),
            Err(Error::InvalidInput)
        );
        assert_eq!(
            ContainerEndpoint::tcp("host:2376", port(), ContainerTls::Required),
            Err(Error::InvalidInput)
        );

        let profile = ContainerProfile::new(id(), "Remote", ContainerEngine::Docker, tcp)
            .unwrap()
            .with_tls_root(absolute("ca.pem"))
            .unwrap();
        assert_eq!(profile.tls_root(), Some(absolute("ca.pem").as_path()));
        assert_eq!(
            profile.clone().with_tls_root("relative.pem").err(),
            Some(Error::InvalidInput)
        );

        let clear = || ContainerEndpoint::tcp("127.0.0.1", port(), ContainerTls::Disabled).unwrap();
        assert_eq!(
            ContainerProfile::new(id(), "Clear", ContainerEngine::Docker, clear())
                .unwrap()
                .with_tls_root(absolute("ca.pem"))
                .err(),
            Some(Error::InvalidInput)
        );
        assert_eq!(
            ContainerProfile::new(id(), "Clear client cert", ContainerEngine::Docker, clear())
                .unwrap()
                .with_client_certificate(absolute("client.pem"), reference())
                .err(),
            Some(Error::InvalidInput)
        );
    }

    #[test]
    fn client_certificates_keep_the_key_as_a_reference() {
        let endpoint = ContainerEndpoint::tcp("127.0.0.1", port(), ContainerTls::Required).unwrap();
        let profile = ContainerProfile::new(id(), "TLS", ContainerEngine::Podman, endpoint)
            .unwrap()
            .with_client_certificate(absolute("client.pem"), reference())
            .unwrap();
        assert_eq!(
            profile.client_certificate(),
            Some(absolute("client.pem").as_path())
        );
        assert_eq!(profile.client_key(), Some(reference()));
        let resolved = resolve_credential(&FixtureStore, owner(), &profile).unwrap();
        assert_eq!(resolved.unwrap().as_bytes(), b"fixture-key");
        assert_eq!(
            resolve_credential(
                &FixtureStore,
                Owner {
                    tenant_id: TenantId::new(1).unwrap(),
                    user_id: UserId::new(3).unwrap(),
                },
                &profile
            )
            .err(),
            Some(Error::NotFound)
        );
        assert!(
            resolve_credential(&FixtureStore, owner(), &profile_placeholder())
                .unwrap()
                .is_none()
        );
    }

    fn profile_placeholder() -> ContainerProfile {
        ContainerProfile::new(
            id(),
            "Local",
            ContainerEngine::Docker,
            ContainerEndpoint::unix(absolute("docker.sock")).unwrap(),
        )
        .unwrap()
    }

    #[test]
    fn cluster_profiles_select_a_context_and_default_namespace() {
        let endpoint = ContainerEndpoint::kubeconfig(absolute("kube-config"))
            .unwrap()
            .with_context("kind-termera")
            .unwrap()
            .with_namespace("default")
            .unwrap();
        assert_eq!(endpoint.context(), Some("kind-termera"));
        assert_eq!(endpoint.namespace(), Some("default"));
        assert_eq!(
            ContainerEndpoint::kubeconfig(absolute("kube-config"))
                .unwrap()
                .with_namespace("Default"),
            Err(Error::InvalidInput)
        );
        assert_eq!(
            ContainerEndpoint::unix(absolute("docker.sock"))
                .unwrap()
                .with_namespace("default"),
            Err(Error::Unsupported)
        );

        let profile =
            ContainerProfile::new(id(), "Cluster", ContainerEngine::Kubernetes, endpoint).unwrap();
        assert!(profile.endpoint().is_kubeconfig());
        assert_eq!(
            profile.clone().with_tls_root("/etc/ca.pem").err(),
            Some(Error::InvalidInput)
        );
        assert_eq!(
            profile
                .clone()
                .with_kubeconfig_policy(KubeconfigPolicy::permissive())
                .unwrap()
                .kubeconfig_policy(),
            KubeconfigPolicy::permissive()
        );
        assert_eq!(
            ContainerProfile::new(
                id(),
                "Cluster",
                ContainerEngine::Kubernetes,
                ContainerEndpoint::unix(absolute("docker.sock")).unwrap()
            )
            .err(),
            Some(Error::InvalidInput)
        );
    }

    #[test]
    fn planned_engines_are_explicit_about_their_endpoint_model() {
        assert_eq!(
            ContainerProfile::new(
                id(),
                "Containerd",
                ContainerEngine::Containerd,
                ContainerEndpoint::unix("/run/containerd/containerd.sock").unwrap()
            )
            .map(|profile| profile.engine()),
            Ok(ContainerEngine::Containerd)
        );
        assert_eq!(
            ContainerProfile::new(
                id(),
                "WSLC",
                ContainerEngine::Wslc,
                ContainerEndpoint::unix("/run/containerd/containerd.sock").unwrap()
            )
            .err(),
            Some(Error::Unsupported)
        );
        assert!(!ContainerEngine::Containerd.is_implemented());
        assert!(ContainerEngine::Kubernetes.is_implemented());
        assert_eq!(ContainerEngine::Podman.to_string(), "podman");
    }
}
