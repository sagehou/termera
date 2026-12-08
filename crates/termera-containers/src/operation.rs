// SPDX-License-Identifier: GPL-3.0-only

//! The operations a provider performs and the read/write split.

use std::fmt;

/// The kind of infrastructure object an operation or a reference addresses.
#[derive(Clone, Copy, Debug, Eq, Hash, Ord, PartialEq, PartialOrd)]
#[non_exhaustive]
pub enum ResourceKind {
    Container,
    Image,
    Network,
    Namespace,
    Pod,
    Deployment,
    Service,
}

impl ResourceKind {
    pub const fn name(self) -> &'static str {
        match self {
            Self::Container => "container",
            Self::Image => "image",
            Self::Network => "network",
            Self::Namespace => "namespace",
            Self::Pod => "pod",
            Self::Deployment => "deployment",
            Self::Service => "service",
        }
    }
}

impl fmt::Display for ResourceKind {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter.write_str(self.name())
    }
}

/// A unit of work exposed by a connection.
///
/// Reads never change infrastructure. Mutations are the operations from
/// [`Operation::StartContainer`] onward; the destructive ones need an operator
/// [`Consent`](crate::Consent) before dispatch.
#[derive(Clone, Copy, Debug, Eq, Hash, Ord, PartialEq, PartialOrd)]
#[repr(u8)]
#[non_exhaustive]
pub enum Operation {
    ListContainers,
    InspectContainer,
    Logs,
    Exec,
    Metrics,
    ListImages,
    ListNetworks,
    ListNamespaces,
    ListPods,
    ListDeployments,
    ListServices,
    StartContainer,
    StopContainer,
    RestartContainer,
    RemoveContainer,
    RemoveImage,
    DeletePod,
    RestartDeployment,
    ScaleDeployment,
    DeleteDeployment,
    DeleteService,
    DeleteNamespace,
}

impl Operation {
    /// Every operation in declaration order.
    pub const ALL: [Self; 22] = [
        Self::ListContainers,
        Self::InspectContainer,
        Self::Logs,
        Self::Exec,
        Self::Metrics,
        Self::ListImages,
        Self::ListNetworks,
        Self::ListNamespaces,
        Self::ListPods,
        Self::ListDeployments,
        Self::ListServices,
        Self::StartContainer,
        Self::StopContainer,
        Self::RestartContainer,
        Self::RemoveContainer,
        Self::RemoveImage,
        Self::DeletePod,
        Self::RestartDeployment,
        Self::ScaleDeployment,
        Self::DeleteDeployment,
        Self::DeleteService,
        Self::DeleteNamespace,
    ];

    pub const fn bit(self) -> u32 {
        1 << (self as u32)
    }

    pub const fn name(self) -> &'static str {
        match self {
            Self::ListContainers => "containers.list",
            Self::InspectContainer => "containers.inspect",
            Self::Logs => "logs.stream",
            Self::Exec => "exec.session",
            Self::Metrics => "metrics.read",
            Self::ListImages => "images.list",
            Self::ListNetworks => "networks.list",
            Self::ListNamespaces => "namespaces.list",
            Self::ListPods => "pods.list",
            Self::ListDeployments => "deployments.list",
            Self::ListServices => "services.list",
            Self::StartContainer => "containers.start",
            Self::StopContainer => "containers.stop",
            Self::RestartContainer => "containers.restart",
            Self::RemoveContainer => "containers.remove",
            Self::RemoveImage => "images.remove",
            Self::DeletePod => "pods.delete",
            Self::RestartDeployment => "deployments.restart",
            Self::ScaleDeployment => "deployments.scale",
            Self::DeleteDeployment => "deployments.delete",
            Self::DeleteService => "services.delete",
            Self::DeleteNamespace => "namespaces.delete",
        }
    }

    /// Whether the operation can change infrastructure. A read-only profile
    /// refuses every mutating operation before a request is sent.
    pub const fn mutates(self) -> bool {
        !self.is_read_only()
    }

    pub const fn is_read_only(self) -> bool {
        matches!(
            self,
            Self::ListContainers
                | Self::InspectContainer
                | Self::Logs
                | Self::Exec
                | Self::Metrics
                | Self::ListImages
                | Self::ListNetworks
                | Self::ListNamespaces
                | Self::ListPods
                | Self::ListDeployments
                | Self::ListServices
        )
    }

    /// Whether the operation destroys an object or its data. Destructive
    /// operations always require a confirmation, independent of the profile.
    pub const fn destructive(self) -> bool {
        matches!(
            self,
            Self::RemoveContainer
                | Self::RemoveImage
                | Self::DeletePod
                | Self::DeleteDeployment
                | Self::DeleteService
                | Self::DeleteNamespace
        )
    }
}

impl fmt::Display for Operation {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter.write_str(self.name())
    }
}

const fn bits_of(operations: &[Operation]) -> u32 {
    let mut bits = 0_u32;
    let mut index = 0;
    while index < operations.len() {
        bits |= operations[index].bit();
        index += 1;
    }
    bits
}

/// The operations a provider or connection implements. Reporting an operation
/// means it is usable; a caller must not offer an action that is absent.
#[derive(Clone, Copy, Default, Eq, PartialEq)]
pub struct OperationSet(u32);

impl OperationSet {
    pub const EMPTY: Self = Self(0);

    /// The read-only operations.
    pub const READ_ONLY: Self = Self(bits_of(&[
        Operation::ListContainers,
        Operation::InspectContainer,
        Operation::Logs,
        Operation::Exec,
        Operation::Metrics,
        Operation::ListImages,
        Operation::ListNetworks,
        Operation::ListNamespaces,
        Operation::ListPods,
        Operation::ListDeployments,
        Operation::ListServices,
    ]));

    /// The container lifecycle operations of a runtime API.
    pub const CONTAINER_LIFECYCLE: Self = Self(bits_of(&[
        Operation::StartContainer,
        Operation::StopContainer,
        Operation::RestartContainer,
        Operation::RemoveContainer,
        Operation::RemoveImage,
    ]));

    /// The workload mutations of a cluster API.
    pub const WORKLOAD_MUTATIONS: Self = Self(bits_of(&[
        Operation::DeletePod,
        Operation::RestartDeployment,
        Operation::ScaleDeployment,
        Operation::DeleteDeployment,
        Operation::DeleteService,
        Operation::DeleteNamespace,
    ]));

    pub const fn empty() -> Self {
        Self::EMPTY
    }

    pub const fn contains(self, operation: Operation) -> bool {
        self.0 & operation.bit() != 0
    }

    pub const fn insert(mut self, operation: Operation) -> Self {
        self.0 |= operation.bit();
        self
    }

    pub const fn union(self, other: Self) -> Self {
        Self(self.0 | other.0)
    }

    pub const fn difference(self, other: Self) -> Self {
        Self(self.0 & !other.0)
    }

    pub const fn intersection(self, other: Self) -> Self {
        Self(self.0 & other.0)
    }

    pub const fn bits(self) -> u32 {
        self.0
    }

    pub const fn is_empty(self) -> bool {
        self.0 == 0
    }

    /// The operations in declaration order, for a capability view or a test.
    pub fn operations(self) -> Vec<Operation> {
        Operation::ALL
            .into_iter()
            .filter(|operation| self.contains(*operation))
            .collect()
    }
}

impl std::ops::BitOr for OperationSet {
    type Output = Self;

    fn bitor(self, other: Self) -> Self {
        self.union(other)
    }
}

impl fmt::Debug for OperationSet {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter
            .debug_list()
            .entries(self.operations().iter().map(|operation| operation.name()))
            .finish()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_operation_bits_cover_the_whole_enum() {
        let mut bits = 0_u32;
        for operation in Operation::ALL {
            assert_eq!(bits & operation.bit(), 0, "{operation} shares a bit");
            bits |= operation.bit();
            assert!(OperationSet::EMPTY.insert(operation).contains(operation));
        }
        assert_eq!(bits.count_ones(), Operation::ALL.len() as u32);
        assert_eq!(
            OperationSet::READ_ONLY
                .union(OperationSet::CONTAINER_LIFECYCLE)
                .union(OperationSet::WORKLOAD_MUTATIONS)
                .bits()
                .count_ones(),
            Operation::ALL.len() as u32
        );
    }

    #[test]
    fn reads_and_mutations_are_disjoint() {
        for operation in Operation::ALL {
            assert_ne!(operation.mutates(), operation.is_read_only(), "{operation}");
            assert!(OperationSet::READ_ONLY.contains(operation) == operation.is_read_only());
        }
        assert!(Operation::Logs.is_read_only());
        assert!(Operation::Exec.is_read_only());
        assert!(Operation::StopContainer.mutates());
        assert!(!Operation::StopContainer.destructive());
        for operation in Operation::ALL {
            if operation.destructive() {
                assert!(operation.mutates());
            }
        }
        assert!(Operation::DeleteNamespace.destructive());
        assert!(Operation::RemoveImage.destructive());
        assert!(!Operation::ScaleDeployment.destructive());
    }

    #[test]
    fn sets_compose_and_describe_themselves() {
        let set = OperationSet::READ_ONLY
            .union(OperationSet::CONTAINER_LIFECYCLE)
            .difference(OperationSet::EMPTY.insert(Operation::Logs));
        assert!(!set.contains(Operation::Logs));
        assert!(set.contains(Operation::ListContainers));
        assert!(set.contains(Operation::RemoveContainer));
        assert!(!set.contains(Operation::DeletePod));
        assert!(format!("{set:?}").contains("containers.start"));
        assert!(!set.is_empty());
        assert!(OperationSet::empty().is_empty());
        assert_eq!(set.intersection(OperationSet::WORKLOAD_MUTATIONS).bits(), 0);
        assert_eq!(set | OperationSet::EMPTY, set);
    }
}
