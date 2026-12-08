// SPDX-License-Identifier: GPL-3.0-only

use std::{
    collections::BTreeMap,
    fmt, io,
    net::{IpAddr, SocketAddr, TcpStream, ToSocketAddrs},
    sync::{Arc, Mutex},
    time::{Duration, Instant, SystemTime},
};

use termera_domain::{Error, Owner, RequestContext};

use crate::{
    audit::{AuditCategory, AuditLog},
    bounded::bounded_text,
    sync::lock,
};

pub const MAX_DIAGNOSTIC_TARGETS: usize = 64;
pub const MAX_DIAGNOSTIC_SCOPES: usize = 16;
pub const MAX_RESOLVED_ADDRESSES: usize = 8;
pub const MIN_DIAGNOSTIC_TIMEOUT: Duration = Duration::from_millis(100);
pub const MAX_DIAGNOSTIC_TIMEOUT: Duration = Duration::from_secs(60);
pub const DEFAULT_DIAGNOSTIC_TIMEOUT: Duration = Duration::from_secs(5);
const MAX_LABEL_CHARS: usize = 64;
const MAX_HOST_CHARS: usize = 253;

/// An opaque, non-zero authorization target identifier.
#[derive(Clone, Copy, Debug, Eq, Hash, Ord, PartialEq, PartialOrd)]
pub struct TargetId(u64);

impl TargetId {
    pub const fn new(value: u64) -> Result<Self, Error> {
        if value == 0 {
            Err(Error::InvalidInput)
        } else {
            Ok(Self(value))
        }
    }

    pub const fn get(self) -> u64 {
        self.0
    }
}

impl fmt::Display for TargetId {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(formatter, "{}", self.0)
    }
}

/// One endpoint the operator explicitly authorized for diagnostics.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct DiagnosticTarget {
    id: TargetId,
    label: String,
    host: String,
    port: u16,
}

impl DiagnosticTarget {
    pub fn new(
        id: TargetId,
        label: impl Into<String>,
        host: impl Into<String>,
        port: u16,
    ) -> Result<Self, Error> {
        if port == 0 {
            return Err(Error::InvalidInput);
        }
        let label: String = label.into();
        let label = bounded_text(&label, MAX_LABEL_CHARS);
        if label.is_empty() {
            return Err(Error::InvalidInput);
        }
        let host = host.into();
        validate_host(&host)?;
        Ok(Self {
            id,
            label,
            host,
            port,
        })
    }

    pub const fn id(&self) -> TargetId {
        self.id
    }

    pub fn label(&self) -> &str {
        &self.label
    }

    pub fn host(&self) -> &str {
        &self.host
    }

    pub const fn port(&self) -> u16 {
        self.port
    }

    fn detail(&self) -> String {
        format!("#{} {}:{}", self.id, self.host, self.port)
    }
}

fn validate_host(host: &str) -> Result<(), Error> {
    if host.is_empty() || host.chars().count() > MAX_HOST_CHARS {
        return Err(Error::InvalidInput);
    }
    let valid = host.chars().all(|character| {
        character.is_ascii_alphanumeric() || matches!(character, '.' | '-' | ':' | '_')
    });
    if !valid || host.starts_with('-') || host.starts_with('.') {
        return Err(Error::InvalidInput);
    }
    Ok(())
}

#[derive(Clone, Debug)]
struct DiagnosticScope {
    owner: Owner,
    targets: BTreeMap<TargetId, DiagnosticTarget>,
}

impl DiagnosticScope {
    fn new(owner: Owner, targets: Vec<DiagnosticTarget>) -> Result<Self, Error> {
        if targets.len() > MAX_DIAGNOSTIC_TARGETS {
            return Err(Error::ResourceExhausted);
        }
        let mut authorized = BTreeMap::new();
        for target in targets {
            if authorized.insert(target.id(), target).is_some() {
                return Err(Error::Conflict);
            }
        }
        Ok(Self {
            owner,
            targets: authorized,
        })
    }
}

/// Per-call diagnostic budget.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct DiagnosticOptions {
    timeout: Duration,
}

impl Default for DiagnosticOptions {
    fn default() -> Self {
        Self {
            timeout: DEFAULT_DIAGNOSTIC_TIMEOUT,
        }
    }
}

impl DiagnosticOptions {
    pub fn new(timeout: Duration) -> Result<Self, Error> {
        if !(MIN_DIAGNOSTIC_TIMEOUT..=MAX_DIAGNOSTIC_TIMEOUT).contains(&timeout) {
            return Err(Error::InvalidInput);
        }
        Ok(Self { timeout })
    }

    pub const fn timeout(self) -> Duration {
        self.timeout
    }
}

/// The reachability result of one authorized target.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum DiagnosticOutcome {
    Reachable,
    Refused,
    TimedOut,
    Unresolved,
    Unreachable,
}

impl DiagnosticOutcome {
    pub const fn code(self) -> &'static str {
        match self {
            Self::Reachable => "reachable",
            Self::Refused => "refused",
            Self::TimedOut => "timed_out",
            Self::Unresolved => "unresolved",
            Self::Unreachable => "unreachable",
        }
    }
}

/// The report for one authorized target.
#[derive(Clone, Debug, PartialEq)]
pub struct DiagnosticReport {
    pub owner: Owner,
    pub target: DiagnosticTarget,
    pub started_at: SystemTime,
    pub elapsed: Duration,
    pub resolved: Vec<IpAddr>,
    pub outcome: DiagnosticOutcome,
    pub local_address: Option<SocketAddr>,
}

impl DiagnosticReport {
    fn detail(&self) -> String {
        self.target.detail()
    }
}

pub(crate) struct DiagnosticObservation {
    pub(crate) resolved: Vec<IpAddr>,
    pub(crate) outcome: DiagnosticOutcome,
    pub(crate) local_address: Option<SocketAddr>,
}

pub(crate) trait Probe: Send + Sync {
    fn probe(
        &self,
        target: &DiagnosticTarget,
        timeout: Duration,
        cancelled: &(dyn Fn() -> bool + Sync),
    ) -> Result<DiagnosticObservation, Error>;
}

#[derive(Clone, Copy, Debug, Default)]
struct SystemProbe;

impl Probe for SystemProbe {
    fn probe(
        &self,
        target: &DiagnosticTarget,
        timeout: Duration,
        cancelled: &(dyn Fn() -> bool + Sync),
    ) -> Result<DiagnosticObservation, Error> {
        if cancelled() {
            return Err(Error::Cancelled);
        }
        let started = Instant::now();
        let addresses = match (target.host(), target.port()).to_socket_addrs() {
            Ok(addresses) => addresses
                .take(MAX_RESOLVED_ADDRESSES)
                .collect::<Vec<SocketAddr>>(),
            Err(_) => {
                return Ok(DiagnosticObservation {
                    resolved: Vec::new(),
                    outcome: DiagnosticOutcome::Unresolved,
                    local_address: None,
                });
            }
        };
        let mut resolved = Vec::new();
        for address in &addresses {
            if !resolved.contains(&address.ip()) {
                resolved.push(address.ip());
            }
        }
        if addresses.is_empty() {
            return Ok(DiagnosticObservation {
                resolved,
                outcome: DiagnosticOutcome::Unresolved,
                local_address: None,
            });
        }

        let mut outcome = DiagnosticOutcome::Unreachable;
        for address in addresses {
            if cancelled() {
                return Err(Error::Cancelled);
            }
            let remaining = timeout.saturating_sub(started.elapsed());
            if remaining.is_zero() {
                outcome = DiagnosticOutcome::TimedOut;
                break;
            }
            match TcpStream::connect_timeout(&address, remaining) {
                Ok(stream) => {
                    return Ok(DiagnosticObservation {
                        resolved,
                        outcome: DiagnosticOutcome::Reachable,
                        local_address: stream.local_addr().ok(),
                    });
                }
                Err(error) => match error.kind() {
                    io::ErrorKind::ConnectionRefused => outcome = DiagnosticOutcome::Refused,
                    io::ErrorKind::TimedOut => outcome = DiagnosticOutcome::TimedOut,
                    _ => {}
                },
            }
        }
        Ok(DiagnosticObservation {
            resolved,
            outcome,
            local_address: None,
        })
    }
}

/// An owner-scoped registry of authorized diagnostic targets.
///
/// A check can only name a target that was explicitly authorized for the
/// request owner. An unknown or foreign target returns `not_found` without
/// resolving or connecting, and the attempt is recorded in the audit log.
pub struct Diagnostics {
    scopes: Mutex<BTreeMap<Owner, DiagnosticScope>>,
    probe: Arc<dyn Probe>,
    audit: Arc<AuditLog>,
}

impl Default for Diagnostics {
    fn default() -> Self {
        Self::new()
    }
}

impl Diagnostics {
    pub fn new() -> Self {
        Self::with_probe(Arc::new(SystemProbe), Arc::new(AuditLog::new()))
    }

    pub(crate) fn with_probe(probe: Arc<dyn Probe>, audit: Arc<AuditLog>) -> Self {
        Self {
            scopes: Mutex::new(BTreeMap::new()),
            probe,
            audit,
        }
    }

    pub fn audit(&self) -> &AuditLog {
        &self.audit
    }

    /// Replaces the owner's authorized targets.
    pub fn authorize(&self, owner: Owner, targets: Vec<DiagnosticTarget>) -> Result<(), Error> {
        let scope = DiagnosticScope::new(owner, targets)?;
        let count = scope.targets.len();
        let replaced = {
            let mut scopes = lock(&self.scopes);
            if !scopes.contains_key(&owner) && scopes.len() >= MAX_DIAGNOSTIC_SCOPES {
                return Err(Error::ResourceExhausted);
            }
            scopes.insert(owner, scope).is_some()
        };
        let outcome = if replaced { "replaced" } else { "authorized" };
        self.audit.record(
            owner,
            AuditCategory::Diagnostics,
            "diagnostics.authorize",
            outcome,
            Some(format!("{count} targets")),
        );
        Ok(())
    }

    /// Removes the owner's scope and reports whether one existed.
    pub fn revoke(&self, owner: Owner) -> bool {
        let removed = lock(&self.scopes).remove(&owner).is_some();
        if removed {
            self.audit.record(
                owner,
                AuditCategory::Diagnostics,
                "diagnostics.revoke",
                "revoked",
                None,
            );
        }
        removed
    }

    /// Returns a snapshot of the owner's authorized targets.
    pub fn targets(&self, owner: Owner) -> Vec<DiagnosticTarget> {
        lock(&self.scopes)
            .get(&owner)
            .map(|scope| scope.targets.values().cloned().collect())
            .unwrap_or_default()
    }

    /// Runs a TCP reachability check for one authorized target.
    pub fn check(
        &self,
        request: RequestContext<'_>,
        target_id: TargetId,
        options: DiagnosticOptions,
    ) -> Result<DiagnosticReport, Error> {
        request.check()?;
        let target = {
            let scopes = lock(&self.scopes);
            scopes.get(&request.owner()).and_then(|scope| {
                if scope.owner == request.owner() {
                    scope.targets.get(&target_id).cloned()
                } else {
                    None
                }
            })
        };
        let Some(target) = target else {
            self.audit.record(
                request.owner(),
                AuditCategory::Diagnostics,
                "diagnostics.check",
                "not_authorized",
                Some(format!("target {target_id}")),
            );
            return Err(Error::NotFound);
        };

        let remaining = request.deadline().saturating_duration_since(Instant::now());
        if remaining.is_zero() {
            self.audit.record(
                request.owner(),
                AuditCategory::Diagnostics,
                "diagnostics.check",
                Error::DeadlineExceeded.code(),
                Some(target.detail()),
            );
            return Err(Error::DeadlineExceeded);
        }
        let timeout = options.timeout().min(remaining);
        let started_at = SystemTime::now();
        let started = Instant::now();
        let cancelled = || request.check().is_err();
        let observation = match self.probe.probe(&target, timeout, &cancelled) {
            Ok(observation) => observation,
            Err(error) => {
                self.audit.record(
                    request.owner(),
                    AuditCategory::Diagnostics,
                    "diagnostics.check",
                    error.code(),
                    Some(target.detail()),
                );
                return Err(error);
            }
        };

        let report = DiagnosticReport {
            owner: request.owner(),
            target,
            started_at,
            elapsed: started.elapsed(),
            resolved: observation.resolved,
            outcome: observation.outcome,
            local_address: observation.local_address,
        };
        self.audit.record(
            report.owner,
            AuditCategory::Diagnostics,
            "diagnostics.check",
            report.outcome.code(),
            Some(report.detail()),
        );
        Ok(report)
    }
}

#[cfg(test)]
mod tests {
    use std::{
        net::TcpListener,
        sync::{
            Arc,
            atomic::{AtomicUsize, Ordering},
        },
    };

    use termera_domain::{TenantId, UserId};

    use super::*;
    use crate::audit::AuditLog;

    fn owner(user: u128) -> Owner {
        Owner {
            tenant_id: TenantId::new(1).unwrap(),
            user_id: UserId::new(user).unwrap(),
        }
    }

    fn target(id: u64, host: &str, port: u16) -> DiagnosticTarget {
        DiagnosticTarget::new(
            TargetId::new(id).unwrap(),
            format!("target-{id}"),
            host,
            port,
        )
        .unwrap()
    }

    struct FakeProbe {
        calls: Arc<AtomicUsize>,
        outcome: DiagnosticOutcome,
    }

    impl Probe for FakeProbe {
        fn probe(
            &self,
            _target: &DiagnosticTarget,
            _timeout: Duration,
            _cancelled: &(dyn Fn() -> bool + Sync),
        ) -> Result<DiagnosticObservation, Error> {
            self.calls.fetch_add(1, Ordering::SeqCst);
            Ok(DiagnosticObservation {
                resolved: vec![IpAddr::V4(std::net::Ipv4Addr::LOCALHOST)],
                outcome: self.outcome,
                local_address: None,
            })
        }
    }

    fn fake(outcome: DiagnosticOutcome) -> (Diagnostics, Arc<AtomicUsize>, Arc<AuditLog>) {
        let calls = Arc::new(AtomicUsize::new(0));
        let audit = Arc::new(AuditLog::new());
        let diagnostics = Diagnostics::with_probe(
            Arc::new(FakeProbe {
                calls: calls.clone(),
                outcome,
            }),
            audit.clone(),
        );
        (diagnostics, calls, audit)
    }

    #[test]
    fn targets_validate_their_identity_and_host() {
        assert_eq!(TargetId::new(0), Err(Error::InvalidInput));
        assert_eq!(TargetId::new(7).unwrap().to_string(), "7");
        assert_eq!(
            DiagnosticTarget::new(TargetId::new(1).unwrap(), "label", "", 443),
            Err(Error::InvalidInput)
        );
        assert_eq!(
            DiagnosticTarget::new(TargetId::new(1).unwrap(), "label", "bad/host", 443),
            Err(Error::InvalidInput)
        );
        assert_eq!(
            DiagnosticTarget::new(TargetId::new(1).unwrap(), "", "example.test", 443),
            Err(Error::InvalidInput)
        );
        assert_eq!(
            DiagnosticTarget::new(TargetId::new(1).unwrap(), "label", "example.test", 0),
            Err(Error::InvalidInput)
        );
        let valid = target(1, "2001:db8::1", 443);
        assert_eq!(valid.host(), "2001:db8::1");
        assert_eq!(valid.port(), 443);
    }

    #[test]
    fn scopes_reject_duplicates_and_oversized_authorization() {
        let diagnostics = Diagnostics::new();
        let owner = owner(1);
        assert_eq!(
            diagnostics.authorize(
                owner,
                vec![target(1, "example.test", 443), target(1, "a.test", 1)]
            ),
            Err(Error::Conflict)
        );
        let mut targets = Vec::new();
        for id in 1..=(MAX_DIAGNOSTIC_TARGETS as u64 + 1) {
            targets.push(target(id, "example.test", 443));
        }
        assert_eq!(
            diagnostics.authorize(owner, targets),
            Err(Error::ResourceExhausted)
        );
    }

    #[test]
    fn only_authorized_targets_reach_the_probe() {
        let (diagnostics, calls, audit) = fake(DiagnosticOutcome::Reachable);
        let owner = owner(1);
        let never = || false;
        let request = RequestContext::new(owner, Instant::now() + Duration::from_secs(5), &never);
        assert_eq!(
            diagnostics.check(
                request,
                TargetId::new(9).unwrap(),
                DiagnosticOptions::default()
            ),
            Err(Error::NotFound)
        );
        assert_eq!(calls.load(Ordering::SeqCst), 0);
        assert_eq!(audit.entries(owner, 0)[0].outcome(), "not_authorized");
    }

    #[test]
    fn a_foreign_owner_cannot_use_an_authorized_scope() {
        let (diagnostics, calls, _audit) = fake(DiagnosticOutcome::Reachable);
        let first = owner(1);
        let second = owner(2);
        diagnostics
            .authorize(first, vec![target(1, "example.test", 443)])
            .unwrap();
        let never = || false;
        let request = RequestContext::new(second, Instant::now() + Duration::from_secs(5), &never);
        assert_eq!(
            diagnostics.check(
                request,
                TargetId::new(1).unwrap(),
                DiagnosticOptions::default()
            ),
            Err(Error::NotFound)
        );
        assert_eq!(calls.load(Ordering::SeqCst), 0);
        assert!(diagnostics.targets(second).is_empty());
        assert_eq!(diagnostics.targets(first).len(), 1);
    }

    #[test]
    fn cancellation_and_expired_deadlines_stop_before_the_probe() {
        let (diagnostics, calls, _audit) = fake(DiagnosticOutcome::Reachable);
        let owner = owner(1);
        diagnostics
            .authorize(owner, vec![target(1, "example.test", 443)])
            .unwrap();

        let cancelled = || true;
        let request =
            RequestContext::new(owner, Instant::now() + Duration::from_secs(5), &cancelled);
        assert_eq!(
            diagnostics.check(
                request,
                TargetId::new(1).unwrap(),
                DiagnosticOptions::default()
            ),
            Err(Error::Cancelled)
        );

        let never = || false;
        let expired = RequestContext::new(owner, Instant::now() - Duration::from_secs(1), &never);
        assert_eq!(
            diagnostics.check(
                expired,
                TargetId::new(1).unwrap(),
                DiagnosticOptions::default()
            ),
            Err(Error::DeadlineExceeded)
        );
        assert_eq!(calls.load(Ordering::SeqCst), 0);
    }

    #[test]
    fn a_loopback_listener_is_reachable_and_audited() {
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let port = listener.local_addr().unwrap().port();
        let diagnostics = Diagnostics::new();
        let owner = owner(1);
        diagnostics
            .authorize(owner, vec![target(1, "127.0.0.1", port)])
            .unwrap();
        let never = || false;
        let request = RequestContext::new(owner, Instant::now() + Duration::from_secs(5), &never);
        let report = diagnostics
            .check(
                request,
                TargetId::new(1).unwrap(),
                DiagnosticOptions::default(),
            )
            .unwrap();
        assert_eq!(report.outcome, DiagnosticOutcome::Reachable);
        assert!(
            report
                .resolved
                .contains(&IpAddr::V4(std::net::Ipv4Addr::LOCALHOST))
        );
        let entries = diagnostics.audit().entries(owner, 0);
        assert_eq!(entries.len(), 2);
        assert_eq!(entries[1].action(), "diagnostics.check");
        assert_eq!(entries[1].outcome(), "reachable");
        drop(listener);
    }

    #[test]
    fn a_closed_loopback_port_is_not_reported_reachable() {
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let port = listener.local_addr().unwrap().port();
        drop(listener);
        let diagnostics = Diagnostics::new();
        let owner = owner(1);
        diagnostics
            .authorize(owner, vec![target(1, "127.0.0.1", port)])
            .unwrap();
        let never = || false;
        let request = RequestContext::new(owner, Instant::now() + Duration::from_secs(5), &never);
        let report = diagnostics
            .check(
                request,
                TargetId::new(1).unwrap(),
                DiagnosticOptions::default(),
            )
            .unwrap();
        assert_ne!(report.outcome, DiagnosticOutcome::Reachable);
    }

    #[test]
    fn reauthorization_replaces_the_previous_scope() {
        let (diagnostics, _calls, _audit) = fake(DiagnosticOutcome::Reachable);
        let owner = owner(1);
        let never = || false;
        diagnostics
            .authorize(owner, vec![target(1, "example.test", 443)])
            .unwrap();
        diagnostics
            .authorize(owner, vec![target(2, "example.test", 8443)])
            .unwrap();
        let request = RequestContext::new(owner, Instant::now() + Duration::from_secs(5), &never);
        assert_eq!(
            diagnostics.check(
                request,
                TargetId::new(1).unwrap(),
                DiagnosticOptions::default()
            ),
            Err(Error::NotFound)
        );
        assert!(
            diagnostics
                .check(
                    request,
                    TargetId::new(2).unwrap(),
                    DiagnosticOptions::default()
                )
                .is_ok()
        );
        assert!(diagnostics.revoke(owner));
        assert!(!diagnostics.revoke(owner));
    }

    #[test]
    fn diagnostic_options_are_bounded() {
        assert_eq!(
            DiagnosticOptions::new(Duration::from_millis(99)),
            Err(Error::InvalidInput)
        );
        assert_eq!(
            DiagnosticOptions::new(Duration::from_secs(61)),
            Err(Error::InvalidInput)
        );
        assert_eq!(
            DiagnosticOptions::new(Duration::from_secs(1))
                .unwrap()
                .timeout(),
            Duration::from_secs(1)
        );
    }
}
