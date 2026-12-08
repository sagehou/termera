// SPDX-License-Identifier: GPL-3.0-only

//! The UI-independent infrastructure resource model.

use std::{collections::BTreeMap, fmt};

use termera_domain::Error;

use crate::{
    operation::{Operation, ResourceKind},
    validate::{valid_dns_label, valid_dns_subdomain, valid_image_reference, valid_runtime_object},
};

/// Maximum items one listing call returns before it reports `resource_exhausted`
/// instead of an unbounded page.
pub const MAX_LIST_ITEMS: usize = 2_000;
/// Maximum bytes in a display text such as a status line or an image tag list.
pub const MAX_TEXT_BYTES: usize = 512;
/// Maximum labels kept for one object.
pub const MAX_LABELS: usize = 64;
/// Maximum port mappings kept for one container or service.
pub const MAX_PORTS: usize = 64;
/// Maximum containers described for one pod.
pub const MAX_POD_CONTAINERS: usize = 64;
/// Maximum command arguments kept from a container inspection.
pub const MAX_COMMAND_ARGS: usize = 64;

/// The lifecycle state of a container.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
#[non_exhaustive]
pub enum ContainerState {
    Created,
    Running,
    Paused,
    Restarting,
    Exited,
    Dead,
    Unknown,
}

impl ContainerState {
    pub fn parse(text: &str) -> Self {
        match text {
            "created" => Self::Created,
            "running" => Self::Running,
            "paused" => Self::Paused,
            "restarting" => Self::Restarting,
            "exited" => Self::Exited,
            "dead" => Self::Dead,
            _ => Self::Unknown,
        }
    }

    pub const fn name(self) -> &'static str {
        match self {
            Self::Created => "created",
            Self::Running => "running",
            Self::Paused => "paused",
            Self::Restarting => "restarting",
            Self::Exited => "exited",
            Self::Dead => "dead",
            Self::Unknown => "unknown",
        }
    }
}

impl fmt::Display for ContainerState {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter.write_str(self.name())
    }
}

/// The scheduling phase of a pod.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
#[non_exhaustive]
pub enum PodPhase {
    Pending,
    Running,
    Succeeded,
    Failed,
    Unknown,
}

impl PodPhase {
    pub fn parse(text: &str) -> Self {
        match text {
            "Pending" => Self::Pending,
            "Running" => Self::Running,
            "Succeeded" => Self::Succeeded,
            "Failed" => Self::Failed,
            _ => Self::Unknown,
        }
    }

    pub const fn name(self) -> &'static str {
        match self {
            Self::Pending => "Pending",
            Self::Running => "Running",
            Self::Succeeded => "Succeeded",
            Self::Failed => "Failed",
            Self::Unknown => "Unknown",
        }
    }
}

/// A published container port.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct PortMapping {
    pub private_port: u16,
    pub public_port: Option<u16>,
    pub protocol: String,
}

/// One container from a runtime listing.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct ContainerSummary {
    pub id: String,
    pub name: String,
    pub image: String,
    pub state: ContainerState,
    pub status: String,
    pub created_at: i64,
    pub labels: BTreeMap<String, String>,
    pub ports: Vec<PortMapping>,
}

impl ContainerSummary {
    /// A short identifier for display and a stable action target. The prefix is
    /// cut on a character boundary, so a non-ASCII identifier never panics.
    pub fn short_id(&self) -> &str {
        match self.id.char_indices().nth(12) {
            Some((index, _)) => &self.id[..index],
            None => self.id.as_str(),
        }
    }

    /// The selector string a caller can pass back to the runtime.
    pub fn reference(&self) -> &str {
        self.id.as_str()
    }
}

/// A container detail from an inspection. It carries configuration and state,
/// never environment values or log content.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct ContainerDetail {
    pub id: String,
    pub name: String,
    pub image: String,
    pub state: ContainerState,
    pub status: String,
    pub created_at: i64,
    pub started_at: Option<i64>,
    pub finished_at: Option<i64>,
    pub exit_code: Option<i64>,
    pub restart_count: u32,
    pub command: Vec<String>,
    pub labels: BTreeMap<String, String>,
}

/// One image from a runtime listing.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct ImageSummary {
    pub id: String,
    pub references: Vec<String>,
    pub size_bytes: u64,
    pub created_at: i64,
}

/// One network, the runtime equivalent of a namespace.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct NetworkSummary {
    pub id: String,
    pub name: String,
    pub driver: String,
    pub scope: String,
}

/// One orchestrator namespace.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct NamespaceSummary {
    pub name: String,
    pub status: String,
    pub created_at: Option<i64>,
}

/// One pod from a cluster listing.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct PodSummary {
    pub namespace: String,
    pub name: String,
    pub phase: PodPhase,
    pub node: Option<String>,
    pub containers: Vec<String>,
    pub restarts: u32,
    pub created_at: Option<i64>,
}

/// One deployment from a cluster listing.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct DeploymentSummary {
    pub namespace: String,
    pub name: String,
    pub replicas: u32,
    pub ready: u32,
    pub available: u32,
    pub image: Option<String>,
    pub created_at: Option<i64>,
}

/// One service from a cluster listing.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct ServiceSummary {
    pub namespace: String,
    pub name: String,
    pub kind: String,
    pub cluster_ip: Option<String>,
    pub ports: Vec<String>,
    pub created_at: Option<i64>,
}

/// A resource usage sample. Absent values mean the runtime did not report the
/// field; they are never approximated.
#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
pub struct ResourceMetrics {
    pub cpu_millicores: Option<u64>,
    pub memory_bytes: Option<u64>,
    pub network_rx_bytes: Option<u64>,
    pub network_tx_bytes: Option<u64>,
    pub pids: Option<u64>,
}

/// A validated reference to one infrastructure object.
#[derive(Clone, Debug, Eq, PartialEq)]
#[non_exhaustive]
pub enum ResourceRef {
    Container { id: String },
    Image { reference: String },
    Network { name: String },
    Namespace { name: String },
    Pod { namespace: String, name: String },
    Deployment { namespace: String, name: String },
    Service { namespace: String, name: String },
}

impl ResourceRef {
    pub fn container(id: impl Into<String>) -> Result<Self, Error> {
        let id = id.into();
        if !valid_runtime_object(&id) {
            return Err(Error::InvalidInput);
        }
        Ok(Self::Container { id })
    }

    pub fn image(reference: impl Into<String>) -> Result<Self, Error> {
        let reference = reference.into();
        if !valid_image_reference(&reference) {
            return Err(Error::InvalidInput);
        }
        Ok(Self::Image { reference })
    }

    pub fn network(name: impl Into<String>) -> Result<Self, Error> {
        let name = name.into();
        if !valid_runtime_object(&name) {
            return Err(Error::InvalidInput);
        }
        Ok(Self::Network { name })
    }

    pub fn namespace(name: impl Into<String>) -> Result<Self, Error> {
        let name = name.into();
        if !valid_dns_label(&name) {
            return Err(Error::InvalidInput);
        }
        Ok(Self::Namespace { name })
    }

    pub fn pod(namespace: impl Into<String>, name: impl Into<String>) -> Result<Self, Error> {
        let (namespace, name) = (namespace.into(), name.into());
        if !valid_dns_label(&namespace) || !valid_dns_subdomain(&name) {
            return Err(Error::InvalidInput);
        }
        Ok(Self::Pod { namespace, name })
    }

    pub fn deployment(
        namespace: impl Into<String>,
        name: impl Into<String>,
    ) -> Result<Self, Error> {
        let (namespace, name) = (namespace.into(), name.into());
        if !valid_dns_label(&namespace) || !valid_dns_subdomain(&name) {
            return Err(Error::InvalidInput);
        }
        Ok(Self::Deployment { namespace, name })
    }

    pub fn service(namespace: impl Into<String>, name: impl Into<String>) -> Result<Self, Error> {
        let (namespace, name) = (namespace.into(), name.into());
        if !valid_dns_label(&namespace) || !valid_dns_subdomain(&name) {
            return Err(Error::InvalidInput);
        }
        Ok(Self::Service { namespace, name })
    }

    pub const fn kind(&self) -> ResourceKind {
        match self {
            Self::Container { .. } => ResourceKind::Container,
            Self::Image { .. } => ResourceKind::Image,
            Self::Network { .. } => ResourceKind::Network,
            Self::Namespace { .. } => ResourceKind::Namespace,
            Self::Pod { .. } => ResourceKind::Pod,
            Self::Deployment { .. } => ResourceKind::Deployment,
            Self::Service { .. } => ResourceKind::Service,
        }
    }

    /// The object name without its namespace.
    pub fn name(&self) -> &str {
        match self {
            Self::Container { id } => id,
            Self::Image { reference } => reference,
            Self::Network { name } | Self::Namespace { name } => name,
            Self::Pod { name, .. } | Self::Deployment { name, .. } | Self::Service { name, .. } => {
                name
            }
        }
    }

    /// The namespace of a namespaced cluster object.
    pub fn namespace_name(&self) -> Option<&str> {
        match self {
            Self::Pod { namespace, .. }
            | Self::Deployment { namespace, .. }
            | Self::Service { namespace, .. } => Some(namespace),
            _ => None,
        }
    }

    /// A display string that never contains credentials.
    pub fn describe(&self) -> String {
        match self {
            Self::Container { id } => format!("container {id}"),
            Self::Image { reference } => format!("image {reference}"),
            Self::Network { name } => format!("network {name}"),
            Self::Namespace { name } => format!("namespace {name}"),
            Self::Pod { namespace, name } => format!("pod {namespace}/{name}"),
            Self::Deployment { namespace, name } => format!("deployment {namespace}/{name}"),
            Self::Service { namespace, name } => format!("service {namespace}/{name}"),
        }
    }

    /// Whether an operation applies to this kind of object. A caller uses it
    /// to refuse a mismatched action before building a request.
    pub fn supports(&self, operation: Operation) -> bool {
        match operation {
            Operation::Logs | Operation::Exec | Operation::Metrics => {
                matches!(self, Self::Container { .. } | Self::Pod { .. })
            }
            Operation::InspectContainer => matches!(self, Self::Container { .. }),
            Operation::StartContainer
            | Operation::StopContainer
            | Operation::RestartContainer
            | Operation::RemoveContainer => matches!(self, Self::Container { .. }),
            Operation::RemoveImage => matches!(self, Self::Image { .. }),
            Operation::DeletePod => matches!(self, Self::Pod { .. }),
            Operation::RestartDeployment
            | Operation::ScaleDeployment
            | Operation::DeleteDeployment => matches!(self, Self::Deployment { .. }),
            Operation::DeleteService => matches!(self, Self::Service { .. }),
            Operation::DeleteNamespace => matches!(self, Self::Namespace { .. }),
            _ => false,
        }
    }
}

impl fmt::Display for ResourceRef {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter.write_str(&self.describe())
    }
}

/// Clamp a display string without splitting a character.
pub(crate) fn bounded(text: &str) -> String {
    if text.len() <= MAX_TEXT_BYTES {
        return text.to_owned();
    }
    let mut end = MAX_TEXT_BYTES;
    while !text.is_char_boundary(end) {
        end -= 1;
    }
    text[..end].to_owned()
}

/// Reject an oversized listing instead of returning an unbounded page.
pub(crate) fn check_list_len(len: usize) -> Result<(), Error> {
    if len > MAX_LIST_ITEMS {
        Err(Error::ResourceExhausted)
    } else {
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn references_reject_path_shaping_input() {
        assert!(ResourceRef::container("web-1").is_ok());
        assert_eq!(
            ResourceRef::container("../etc").err(),
            Some(Error::InvalidInput)
        );
        assert_eq!(
            ResourceRef::pod("default", "web-1").unwrap().describe(),
            "pod default/web-1"
        );
        assert_eq!(
            ResourceRef::pod("Default", "web-1").err(),
            Some(Error::InvalidInput)
        );
        assert_eq!(
            ResourceRef::namespace("kube-system").unwrap().name(),
            "kube-system"
        );
        assert_eq!(
            ResourceRef::service("default", "web")
                .unwrap()
                .namespace_name(),
            Some("default")
        );
        assert!(ResourceRef::image("registry:5000/app:1").is_ok());
        assert_eq!(
            ResourceRef::image("../app").err(),
            Some(Error::InvalidInput)
        );
    }

    #[test]
    fn operations_apply_to_the_matching_object_kinds() {
        let container = ResourceRef::container("web").unwrap();
        let pod = ResourceRef::pod("default", "web").unwrap();
        assert!(container.supports(Operation::Logs));
        assert!(pod.supports(Operation::Exec));
        assert!(!pod.supports(Operation::StartContainer));
        assert!(!container.supports(Operation::DeletePod));
        assert!(
            ResourceRef::deployment("default", "web")
                .unwrap()
                .supports(Operation::ScaleDeployment)
        );
        assert!(
            ResourceRef::namespace("default")
                .unwrap()
                .supports(Operation::DeleteNamespace)
        );
        assert_eq!(container.kind(), ResourceKind::Container);
        assert_eq!(pod.kind().name(), "pod");
    }

    #[test]
    fn display_text_is_bounded_and_states_parse() {
        assert_eq!(bounded("short"), "short");
        let long = "ü".repeat(MAX_TEXT_BYTES);
        let bounded_text = bounded(&long);
        assert!(bounded_text.len() <= MAX_TEXT_BYTES);
        assert!(long.starts_with(&bounded_text));
        assert_eq!(ContainerState::parse("running"), ContainerState::Running);
        assert_eq!(ContainerState::parse("weird"), ContainerState::Unknown);
        assert_eq!(PodPhase::parse("Failed"), PodPhase::Failed);
        assert_eq!(PodPhase::Unknown.name(), "Unknown");
        assert_eq!(
            check_list_len(MAX_LIST_ITEMS + 1),
            Err(Error::ResourceExhausted)
        );
        assert!(check_list_len(0).is_ok());
    }

    #[test]
    fn short_ids_never_split_a_character_or_panic_on_non_ascii() {
        let mut summary = ContainerSummary {
            id: "é".repeat(14),
            name: "web".into(),
            image: "nginx".into(),
            state: ContainerState::Running,
            status: "Up".into(),
            created_at: 0,
            labels: BTreeMap::new(),
            ports: Vec::new(),
        };
        assert_eq!(summary.short_id(), "é".repeat(12));
        assert!(summary.short_id().len() <= 12 * "é".len());
        summary.id = "0123456789\u{e9}tail".into();
        assert_eq!(summary.short_id(), "0123456789\u{e9}t");
        summary.id = "0123456789ab\u{e9}".into();
        assert_eq!(summary.short_id(), "0123456789ab");
        summary.id = String::new();
        assert_eq!(summary.short_id(), "");
    }

    #[test]
    fn short_ids_never_split_a_character() {
        let summary = ContainerSummary {
            id: "0123456789abcdef".into(),
            name: "web".into(),
            image: "nginx".into(),
            state: ContainerState::Running,
            status: "Up".into(),
            created_at: 0,
            labels: BTreeMap::new(),
            ports: Vec::new(),
        };
        assert_eq!(summary.short_id(), "0123456789ab");
        assert_eq!(summary.reference(), "0123456789abcdef");
    }
}
