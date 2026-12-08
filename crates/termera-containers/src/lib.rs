// SPDX-License-Identifier: GPL-3.0-only

//! Container runtime and orchestrator provider contracts.
//!
//! The framework is independent of the UI. An application resolves a
//! [`ContainerProfile`] to a [`ContainerProvider`], opens a
//! [`ContainerConnection`] for the request owner, and consumes bounded
//! [`LogStream`]s and [`ExecSession`]s. Every mutation is described by an
//! [`ActionPlan`], requires the operator's [`Consent`], and is recorded in a
//! bounded [`AuditLog`].
//!
//! Docker and Podman speak the documented Engine API; Kubernetes speaks the
//! cluster HTTP API with the credentials of one kubeconfig context. Containerd
//! and WSLC are reserved engine values without an adapter in this increment.
#![forbid(unsafe_code)]

mod action;
mod docker;
mod exec;
mod http;
mod kube;
mod logs;
mod operation;
mod podman;
mod profile;
mod provider;
mod resource;
mod stream;
mod tls;
mod validate;

pub use action::{
    AUDIT_CAPACITY, Action, ActionOutcome, ActionPlan, AuditEntry, AuditLog, Consent,
    MAX_AUDIT_CAPACITY, MAX_GRACE_SECS, MAX_REPLICAS, MAX_TIMEOUT_SECS,
};
pub use docker::DockerProvider;
pub use exec::{
    EXEC_INPUT_QUEUE, EXEC_OUTPUT_QUEUE, ExecChunk, ExecRequest, ExecSession, ExecStreamKind,
    MAX_EXEC_ARG_BYTES, MAX_EXEC_ARGS, MAX_EXEC_CHUNK_BYTES, MAX_EXEC_TOTAL_BYTES,
};
pub use kube::KubeProvider;
pub use logs::{
    LOG_QUEUE_DEPTH, LogBatch, LogLine, LogOptions, LogStream, LogStreamKind, MAX_LOG_BATCH_BYTES,
    MAX_LOG_BATCH_LINES, MAX_LOG_LINE_BYTES, MAX_LOG_TAIL,
};
pub use operation::{Operation, OperationSet, ResourceKind};
pub use podman::PodmanProvider;
pub use profile::{
    AccessPolicy, ContainerEndpoint, ContainerEngine, ContainerProfile, ContainerTls,
    KubeconfigPolicy, MAX_HOST_BYTES, MAX_LABEL_BYTES, MAX_PATH_BYTES, resolve_credential,
};
pub use provider::{ContainerConnection, ContainerProvider, ContainerProviders};
pub use resource::{
    ContainerDetail, ContainerState, ContainerSummary, DeploymentSummary, ImageSummary,
    MAX_COMMAND_ARGS, MAX_LABELS, MAX_LIST_ITEMS, MAX_POD_CONTAINERS, MAX_PORTS, MAX_TEXT_BYTES,
    NamespaceSummary, NetworkSummary, PodPhase, PodSummary, PortMapping, ResourceMetrics,
    ResourceRef, ServiceSummary,
};
pub use stream::{CANCEL_POLL_INTERVAL, StreamControl};
