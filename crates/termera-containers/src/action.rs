// SPDX-License-Identifier: GPL-3.0-only

//! Mutating actions, their operating previews, and the bounded audit history.

use std::{
    collections::VecDeque,
    fmt,
    sync::Mutex,
    time::{SystemTime, UNIX_EPOCH},
};

use termera_domain::{ConnectionId, Error};

use crate::{
    operation::Operation,
    profile::ContainerEngine,
    resource::ResourceRef,
    validate::{valid_dns_label, valid_dns_subdomain, valid_image_reference, valid_runtime_object},
};

/// Default number of actions an audit log keeps.
pub const AUDIT_CAPACITY: usize = 256;
/// Largest audit log this framework accepts.
pub const MAX_AUDIT_CAPACITY: usize = 4_096;
/// Longest stop/restart grace period a caller may request.
pub const MAX_TIMEOUT_SECS: u32 = 300;
/// Longest pod grace period a caller may request.
pub const MAX_GRACE_SECS: u64 = 3_600;
/// Largest replica count a caller may request.
pub const MAX_REPLICAS: u32 = 10_000;

/// One mutating operation with its validated parameters.
///
/// Every variant maps to exactly one [`Operation`]; the constructor checks the
/// identifier grammar so an action can never reshape a request path.
#[derive(Clone, Debug, Eq, PartialEq)]
#[non_exhaustive]
pub enum Action {
    StartContainer {
        id: String,
    },
    StopContainer {
        id: String,
        timeout_secs: u32,
    },
    RestartContainer {
        id: String,
        timeout_secs: u32,
    },
    RemoveContainer {
        id: String,
        force: bool,
    },
    RemoveImage {
        reference: String,
        force: bool,
    },
    DeletePod {
        namespace: String,
        name: String,
        grace_secs: Option<u64>,
    },
    RestartDeployment {
        namespace: String,
        name: String,
    },
    ScaleDeployment {
        namespace: String,
        name: String,
        replicas: u32,
    },
    DeleteDeployment {
        namespace: String,
        name: String,
    },
    DeleteService {
        namespace: String,
        name: String,
    },
    DeleteNamespace {
        name: String,
    },
}

impl Action {
    pub fn start_container(id: impl Into<String>) -> Result<Self, Error> {
        let id = id.into();
        if !valid_runtime_object(&id) {
            return Err(Error::InvalidInput);
        }
        Ok(Self::StartContainer { id })
    }

    pub fn stop_container(id: impl Into<String>, timeout_secs: u32) -> Result<Self, Error> {
        let id = id.into();
        if !valid_runtime_object(&id) || timeout_secs > MAX_TIMEOUT_SECS {
            return Err(Error::InvalidInput);
        }
        Ok(Self::StopContainer { id, timeout_secs })
    }

    pub fn restart_container(id: impl Into<String>, timeout_secs: u32) -> Result<Self, Error> {
        let id = id.into();
        if !valid_runtime_object(&id) || timeout_secs > MAX_TIMEOUT_SECS {
            return Err(Error::InvalidInput);
        }
        Ok(Self::RestartContainer { id, timeout_secs })
    }

    pub fn remove_container(id: impl Into<String>, force: bool) -> Result<Self, Error> {
        let id = id.into();
        if !valid_runtime_object(&id) {
            return Err(Error::InvalidInput);
        }
        Ok(Self::RemoveContainer { id, force })
    }

    pub fn remove_image(reference: impl Into<String>, force: bool) -> Result<Self, Error> {
        let reference = reference.into();
        if !valid_image_reference(&reference) {
            return Err(Error::InvalidInput);
        }
        Ok(Self::RemoveImage { reference, force })
    }

    pub fn delete_pod(
        namespace: impl Into<String>,
        name: impl Into<String>,
        grace_secs: Option<u64>,
    ) -> Result<Self, Error> {
        let (namespace, name) = (namespace.into(), name.into());
        if !valid_dns_label(&namespace)
            || !valid_dns_subdomain(&name)
            || grace_secs.is_some_and(|grace| grace > MAX_GRACE_SECS)
        {
            return Err(Error::InvalidInput);
        }
        Ok(Self::DeletePod {
            namespace,
            name,
            grace_secs,
        })
    }

    pub fn restart_deployment(
        namespace: impl Into<String>,
        name: impl Into<String>,
    ) -> Result<Self, Error> {
        let (namespace, name) = (namespace.into(), name.into());
        if !valid_dns_label(&namespace) || !valid_dns_subdomain(&name) {
            return Err(Error::InvalidInput);
        }
        Ok(Self::RestartDeployment { namespace, name })
    }

    pub fn scale_deployment(
        namespace: impl Into<String>,
        name: impl Into<String>,
        replicas: u32,
    ) -> Result<Self, Error> {
        let (namespace, name) = (namespace.into(), name.into());
        if !valid_dns_label(&namespace) || !valid_dns_subdomain(&name) || replicas > MAX_REPLICAS {
            return Err(Error::InvalidInput);
        }
        Ok(Self::ScaleDeployment {
            namespace,
            name,
            replicas,
        })
    }

    pub fn delete_deployment(
        namespace: impl Into<String>,
        name: impl Into<String>,
    ) -> Result<Self, Error> {
        let (namespace, name) = (namespace.into(), name.into());
        if !valid_dns_label(&namespace) || !valid_dns_subdomain(&name) {
            return Err(Error::InvalidInput);
        }
        Ok(Self::DeleteDeployment { namespace, name })
    }

    pub fn delete_service(
        namespace: impl Into<String>,
        name: impl Into<String>,
    ) -> Result<Self, Error> {
        let (namespace, name) = (namespace.into(), name.into());
        if !valid_dns_label(&namespace) || !valid_dns_subdomain(&name) {
            return Err(Error::InvalidInput);
        }
        Ok(Self::DeleteService { namespace, name })
    }

    pub fn delete_namespace(name: impl Into<String>) -> Result<Self, Error> {
        let name = name.into();
        if !valid_dns_label(&name) {
            return Err(Error::InvalidInput);
        }
        Ok(Self::DeleteNamespace { name })
    }

    pub const fn operation(&self) -> Operation {
        match self {
            Self::StartContainer { .. } => Operation::StartContainer,
            Self::StopContainer { .. } => Operation::StopContainer,
            Self::RestartContainer { .. } => Operation::RestartContainer,
            Self::RemoveContainer { .. } => Operation::RemoveContainer,
            Self::RemoveImage { .. } => Operation::RemoveImage,
            Self::DeletePod { .. } => Operation::DeletePod,
            Self::RestartDeployment { .. } => Operation::RestartDeployment,
            Self::ScaleDeployment { .. } => Operation::ScaleDeployment,
            Self::DeleteDeployment { .. } => Operation::DeleteDeployment,
            Self::DeleteService { .. } => Operation::DeleteService,
            Self::DeleteNamespace { .. } => Operation::DeleteNamespace,
        }
    }

    pub const fn destructive(&self) -> bool {
        self.operation().destructive()
    }

    /// The object the action changes, rebuilt from the validated fields.
    pub fn resource(&self) -> ResourceRef {
        match self {
            Self::StartContainer { id }
            | Self::StopContainer { id, .. }
            | Self::RestartContainer { id, .. }
            | Self::RemoveContainer { id, .. } => ResourceRef::Container { id: id.clone() },
            Self::RemoveImage { reference, .. } => ResourceRef::Image {
                reference: reference.clone(),
            },
            Self::DeletePod {
                namespace, name, ..
            } => ResourceRef::Pod {
                namespace: namespace.clone(),
                name: name.clone(),
            },
            Self::RestartDeployment { namespace, name }
            | Self::ScaleDeployment {
                namespace, name, ..
            }
            | Self::DeleteDeployment { namespace, name } => ResourceRef::Deployment {
                namespace: namespace.clone(),
                name: name.clone(),
            },
            Self::DeleteService { namespace, name } => ResourceRef::Service {
                namespace: namespace.clone(),
                name: name.clone(),
            },
            Self::DeleteNamespace { name } => ResourceRef::Namespace { name: name.clone() },
        }
    }

    /// The target of the action as a display string.
    pub fn target(&self) -> String {
        self.resource().describe()
    }
}

/// The operating preview of an action, captured before it runs.
///
/// A plan is read-only: producing one inspects the current object. Applying a
/// plan requires a matching [`Consent`] on the same connection and refuses a
/// stale plan with `source_changed`.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct ActionPlan {
    engine: ContainerEngine,
    connection: ConnectionId,
    action: Action,
    preview: String,
    destructive: bool,
    token: u64,
}

impl ActionPlan {
    /// Assemble a plan after the adapter read the current object state.
    pub(crate) fn new(
        engine: ContainerEngine,
        connection: ConnectionId,
        action: Action,
        preview: String,
    ) -> Self {
        let destructive = action.destructive();
        let target = action.target();
        let operation = action.operation();
        let connection_text = connection.to_string();
        let token = fingerprint(&[
            engine.name(),
            connection_text.as_str(),
            operation.name(),
            target.as_str(),
            preview.as_str(),
        ]);
        Self {
            engine,
            connection,
            action,
            preview,
            destructive,
            token,
        }
    }

    pub const fn engine(&self) -> ContainerEngine {
        self.engine
    }

    /// The profile the plan was captured on. A consent approves this connection
    /// only.
    pub const fn connection(&self) -> ConnectionId {
        self.connection
    }

    pub const fn operation(&self) -> Operation {
        self.action.operation()
    }

    pub fn action(&self) -> &Action {
        &self.action
    }

    pub fn target(&self) -> String {
        self.action.target()
    }

    /// What the operator is asked to confirm, for example the container's
    /// current state. It never contains credentials.
    pub fn preview(&self) -> &str {
        &self.preview
    }

    pub const fn destructive(&self) -> bool {
        self.destructive
    }

    pub const fn token(&self) -> u64 {
        self.token
    }
}

/// The operator's approval of one specific plan.
///
/// The token covers the connection, engine, operation, target, and preview, so
/// approving one plan cannot authorize a different action, a plan whose preview
/// has changed, or the same action on another connection.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct Consent {
    token: u64,
    approved_at: i64,
}

impl Consent {
    pub fn approve(plan: &ActionPlan) -> Self {
        Self {
            token: plan.token(),
            approved_at: now(),
        }
    }

    pub const fn token(self) -> u64 {
        self.token
    }

    pub const fn approved_at(self) -> i64 {
        self.approved_at
    }

    pub(crate) fn authorizes(self, plan: &ActionPlan) -> bool {
        self.token == plan.token()
    }

    /// A consent for an arbitrary token, so a test can prove that a forged or
    /// mismatched approval is refused.
    #[cfg(test)]
    pub(crate) fn forged(token: u64) -> Self {
        Self {
            token,
            approved_at: 0,
        }
    }
}

/// The result of an applied action.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct ActionOutcome {
    pub engine: ContainerEngine,
    pub operation: Operation,
    pub target: String,
    pub destructive: bool,
    pub started_at: i64,
}

impl ActionOutcome {
    pub(crate) fn applied(plan: &ActionPlan) -> Self {
        Self {
            engine: plan.engine(),
            operation: plan.operation(),
            target: plan.target(),
            destructive: plan.destructive(),
            started_at: now(),
        }
    }
}

/// One audit record. It carries no request payload and no credential; a
/// `code` is the stable domain error code, or `applied` for a success.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct AuditEntry {
    pub engine: ContainerEngine,
    pub operation: Operation,
    pub target: String,
    pub started_at: i64,
    pub code: &'static str,
}

/// A bounded, owner-scoped, in-memory action history.
///
/// It is never persisted and never logged. The oldest record is evicted when
/// the ring is full.
pub struct AuditLog {
    capacity: usize,
    entries: Mutex<VecDeque<AuditEntry>>,
}

impl AuditLog {
    pub fn new(capacity: usize) -> Result<Self, Error> {
        if capacity == 0 || capacity > MAX_AUDIT_CAPACITY {
            return Err(Error::InvalidInput);
        }
        Ok(Self {
            capacity,
            entries: Mutex::new(VecDeque::with_capacity(capacity)),
        })
    }

    pub fn record(&self, entry: AuditEntry) {
        let mut entries = self
            .entries
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        if entries.len() == self.capacity {
            entries.pop_front();
        }
        entries.push_back(entry);
    }

    pub fn record_outcome(&self, plan: &ActionPlan, started_at: i64, result: Result<(), Error>) {
        self.record(AuditEntry {
            engine: plan.engine(),
            operation: plan.operation(),
            target: plan.target(),
            started_at,
            code: match result {
                Ok(()) => "applied",
                Err(error) => error.code(),
            },
        });
    }

    pub fn entries(&self) -> Vec<AuditEntry> {
        let entries = self
            .entries
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        entries.iter().cloned().collect()
    }

    pub fn len(&self) -> usize {
        self.entries
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .len()
    }

    pub fn is_empty(&self) -> bool {
        self.len() == 0
    }

    pub const fn capacity(&self) -> usize {
        self.capacity
    }
}

impl fmt::Debug for AuditLog {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter
            .debug_struct("AuditLog")
            .field("capacity", &self.capacity)
            .field("len", &self.len())
            .finish()
    }
}

impl Default for AuditLog {
    fn default() -> Self {
        Self {
            capacity: AUDIT_CAPACITY,
            entries: Mutex::new(VecDeque::with_capacity(AUDIT_CAPACITY)),
        }
    }
}

/// Unix seconds, or zero when the clock is before the epoch.
pub(crate) fn now() -> i64 {
    match SystemTime::now().duration_since(UNIX_EPOCH) {
        Ok(elapsed) => i64::try_from(elapsed.as_secs()).unwrap_or(i64::MAX),
        Err(_) => 0,
    }
}

fn fingerprint(parts: &[&str]) -> u64 {
    let mut hash = 0xcbf2_9ce4_8422_2325_u64;
    for part in parts {
        for byte in part.as_bytes() {
            hash ^= u64::from(*byte);
            hash = hash.wrapping_mul(0x0000_0100_0000_01b3);
        }
        hash ^= 0xff;
        hash = hash.wrapping_mul(0x0000_0100_0000_01b3);
    }
    hash
}

#[cfg(test)]
mod tests {
    use super::*;

    fn connection() -> ConnectionId {
        ConnectionId::new(5).unwrap()
    }

    fn plan(action: Action, preview: &str) -> ActionPlan {
        ActionPlan::new(
            ContainerEngine::Docker,
            connection(),
            action,
            preview.to_owned(),
        )
    }

    #[test]
    fn actions_validate_their_identifiers() {
        assert_eq!(
            Action::start_container("../escape").err(),
            Some(Error::InvalidInput)
        );
        assert_eq!(
            Action::stop_container("web", MAX_TIMEOUT_SECS + 1).err(),
            Some(Error::InvalidInput)
        );
        assert_eq!(
            Action::delete_pod("default", "web", Some(MAX_GRACE_SECS + 1)).err(),
            Some(Error::InvalidInput)
        );
        assert_eq!(
            Action::scale_deployment("default", "web", MAX_REPLICAS + 1).err(),
            Some(Error::InvalidInput)
        );
        assert_eq!(
            Action::delete_namespace("Team").err(),
            Some(Error::InvalidInput)
        );

        let remove = Action::remove_container("web-1", true).unwrap();
        assert_eq!(remove.operation(), Operation::RemoveContainer);
        assert!(remove.destructive());
        assert_eq!(remove.target(), "container web-1");
        assert_eq!(remove.resource().kind(), crate::ResourceKind::Container);
        let scale = Action::scale_deployment("default", "web", 3).unwrap();
        assert_eq!(scale.target(), "deployment default/web");
        assert!(!scale.destructive());
    }

    #[test]
    fn a_plan_token_covers_connection_engine_action_target_and_preview() {
        let action = Action::remove_container("web-1", false).unwrap();
        let first = plan(action.clone(), "container web-1 is running");
        let same = plan(action.clone(), "container web-1 is running");
        let changed = plan(action, "container web-1 is stopped");
        let other_engine = ActionPlan::new(
            ContainerEngine::Podman,
            connection(),
            Action::remove_container("web-1", false).unwrap(),
            "container web-1 is running".into(),
        );
        let other_connection = ActionPlan::new(
            ContainerEngine::Docker,
            ConnectionId::new(6).unwrap(),
            Action::remove_container("web-1", false).unwrap(),
            "container web-1 is running".into(),
        );
        assert_eq!(first.token(), same.token());
        assert_ne!(first.token(), changed.token());
        assert_ne!(first.token(), other_engine.token());
        assert_ne!(first.token(), other_connection.token());
        assert_eq!(first.connection(), connection());
        assert_ne!(first.connection(), other_connection.connection());
        assert!(first.destructive());
        assert_eq!(first.operation(), Operation::RemoveContainer);
        assert_eq!(first.target(), "container web-1");
        assert_eq!(first.preview(), "container web-1 is running");
        assert!(Consent::approve(&first).authorizes(&same));
        assert!(!Consent::approve(&first).authorizes(&changed));
    }

    #[test]
    fn the_audit_ring_is_bounded_and_keeps_the_newest_records() {
        let log = AuditLog::new(2).unwrap();
        assert!(log.is_empty());
        for index in 0..3 {
            let action = Action::start_container(format!("web-{index}")).unwrap();
            let plan = plan(action, "created");
            log.record_outcome(&plan, index, Ok(()));
        }
        let entries = log.entries();
        assert_eq!(entries.len(), 2);
        assert_eq!(entries[0].target, "container web-1");
        assert_eq!(entries[1].target, "container web-2");
        assert_eq!(entries[1].code, "applied");
        assert_eq!(log.capacity(), 2);
        assert_eq!(AuditLog::new(0).err(), Some(Error::InvalidInput));
        assert_eq!(
            AuditLog::new(MAX_AUDIT_CAPACITY + 1).err(),
            Some(Error::InvalidInput)
        );
        assert!(format!("{log:?}").contains("capacity: 2"));
    }

    #[test]
    fn failures_are_audited_with_a_stable_code() {
        let log = AuditLog::default();
        let plan = plan(
            Action::remove_image("nginx:1.27", false).unwrap(),
            "image nginx:1.27",
        );
        log.record_outcome(&plan, 7, Err(Error::PermissionDenied));
        let entries = log.entries();
        assert_eq!(entries.len(), 1);
        assert_eq!(entries[0].code, "permission_denied");
        assert_eq!(entries[0].started_at, 7);
        assert_eq!(entries[0].engine, ContainerEngine::Docker);
        assert_eq!(log.capacity(), AUDIT_CAPACITY);
        assert!(now() > 0);
    }

    #[test]
    fn outcomes_echo_the_plan_without_payloads() {
        let plan = plan(
            Action::delete_namespace("staging").unwrap(),
            "namespace staging holds 3 pods",
        );
        let outcome = ActionOutcome::applied(&plan);
        assert_eq!(outcome.operation, Operation::DeleteNamespace);
        assert_eq!(outcome.target, "namespace staging");
        assert!(outcome.destructive);
        assert_eq!(outcome.engine, ContainerEngine::Docker);
    }
}
