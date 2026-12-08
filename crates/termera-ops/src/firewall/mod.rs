// SPDX-License-Identifier: GPL-3.0-only

use std::{
    collections::BTreeMap,
    hash::{DefaultHasher, Hash, Hasher},
    sync::{
        atomic::{AtomicU64, Ordering},
        Arc, Mutex,
    },
    time::{Duration, Instant, SystemTime},
};

use termera_domain::{Error, Owner, RequestContext};

use crate::{
    audit::{AuditCategory, AuditLog},
    bounded::{bounded_text, BoundedList},
    clock::{Clock, SystemClock},
    command::{CommandOutput, CommandRunner, SystemRunner, DEFAULT_COMMAND_TIMEOUT},
    platform::HostPlatform,
    sync::lock,
};

/// Maximum firewall rules returned by one status read.
pub const MAX_FIREWALL_RULES: usize = 512;
/// Maximum unconsumed confirmation plans retained by one service.
pub const MAX_FIREWALL_PLANS: usize = 32;
/// Default lifetime of a confirmation plan.
pub const FIREWALL_PLAN_TTL: Duration = Duration::from_secs(120);
#[cfg(test)]
const MIN_PLAN_TTL: Duration = Duration::from_secs(1);
#[cfg(test)]
const MAX_PLAN_TTL: Duration = Duration::from_secs(3600);
const MAX_SERVICE_CHARS: usize = 64;

static NEXT_INSTANCE: AtomicU64 = AtomicU64::new(1);

/// A firewall command adapter.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum FirewallBackendKind {
    Firewalld,
    Ufw,
}

impl FirewallBackendKind {
    pub const fn code(self) -> &'static str {
        match self {
            Self::Firewalld => "firewalld",
            Self::Ufw => "ufw",
        }
    }

    /// Whether this increment has a command adapter for the platform.
    pub const fn supported_on(self, platform: HostPlatform) -> bool {
        platform.supports_firewall()
    }
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum FirewallProtocol {
    Tcp,
    Udp,
}

impl FirewallProtocol {
    pub const fn code(self) -> &'static str {
        match self {
            Self::Tcp => "tcp",
            Self::Udp => "udp",
        }
    }

    const fn argument(self) -> &'static str {
        match self {
            Self::Tcp => "tcp",
            Self::Udp => "udp",
        }
    }
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum FirewallAction {
    Allow,
    Deny,
}

impl FirewallAction {
    pub const fn code(self) -> &'static str {
        match self {
            Self::Allow => "allow",
            Self::Deny => "deny",
        }
    }
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub enum FirewallRuleKind {
    Port { port: u16, protocol: FirewallProtocol },
    Service { name: String },
}

impl FirewallRuleKind {
    fn spec(&self) -> String {
        match self {
            Self::Port { port, protocol } => format!("{port}/{}", protocol.argument()),
            Self::Service { name } => name.clone(),
        }
    }
}

/// One allow or deny rule for a port or service.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct FirewallRule {
    action: FirewallAction,
    kind: FirewallRuleKind,
}

impl FirewallRule {
    pub fn port(
        action: FirewallAction,
        port: u16,
        protocol: FirewallProtocol,
    ) -> Result<Self, Error> {
        if port == 0 {
            return Err(Error::InvalidInput);
        }
        Ok(Self {
            action,
            kind: FirewallRuleKind::Port { port, protocol },
        })
    }

    pub fn service(action: FirewallAction, name: impl Into<String>) -> Result<Self, Error> {
        let name = name.into();
        validate_service_name(&name)?;
        Ok(Self {
            action,
            kind: FirewallRuleKind::Service { name },
        })
    }

    pub const fn action(&self) -> FirewallAction {
        self.action
    }

    pub const fn kind(&self) -> &FirewallRuleKind {
        &self.kind
    }

    pub fn spec(&self) -> String {
        self.kind.spec()
    }

    pub fn describe(&self) -> String {
        match &self.kind {
            FirewallRuleKind::Port { port, protocol } => format!(
                "{} {} port {port}",
                self.action.code(),
                protocol.code().to_ascii_uppercase()
            ),
            FirewallRuleKind::Service { name } => {
                format!("{} service {name}", self.action.code())
            }
        }
    }
}

fn validate_service_name(name: &str) -> Result<(), Error> {
    let valid = !name.is_empty()
        && name.chars().count() <= MAX_SERVICE_CHARS
        && name.chars().next().is_some_and(|first| {
            first.is_ascii_alphanumeric() || matches!(first, '_' | '.')
        })
        && name.chars().all(|character| {
            character.is_ascii_alphanumeric() || matches!(character, '_' | '-' | '.')
        });
    if valid {
        Ok(())
    } else {
        Err(Error::InvalidInput)
    }
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum FirewallChangeKind {
    Apply,
    Remove,
}

impl FirewallChangeKind {
    pub const fn code(self) -> &'static str {
        match self {
            Self::Apply => "apply",
            Self::Remove => "remove",
        }
    }
}

/// A rule addition or removal awaiting operator confirmation.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct FirewallChange {
    kind: FirewallChangeKind,
    rule: FirewallRule,
}

impl FirewallChange {
    pub fn apply(rule: FirewallRule) -> Self {
        Self {
            kind: FirewallChangeKind::Apply,
            rule,
        }
    }

    pub fn remove(rule: FirewallRule) -> Self {
        Self {
            kind: FirewallChangeKind::Remove,
            rule,
        }
    }

    pub const fn kind(&self) -> FirewallChangeKind {
        self.kind
    }

    pub const fn rule(&self) -> &FirewallRule {
        &self.rule
    }

    pub fn describe(&self) -> String {
        match self.kind {
            FirewallChangeKind::Apply => self.rule.describe(),
            FirewallChangeKind::Remove => format!("remove {}", self.rule.spec()),
        }
    }
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct FirewallCapabilities {
    pub allow: bool,
    pub deny: bool,
    pub services: bool,
    pub persistent: bool,
}

/// One rendered rule row from a backend status read.
#[derive(Clone, Debug, Default, Eq, PartialEq)]
pub struct FirewallRuleView {
    pub rule: String,
    pub action: String,
    pub source: String,
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub struct FirewallStatus {
    pub backend: FirewallBackendKind,
    pub enabled: bool,
    pub rules: BoundedList<FirewallRuleView>,
    pub detail: Option<String>,
}

#[derive(Debug)]
struct PendingPlan {
    owner: Owner,
    expires: Instant,
    signature: u64,
}

#[derive(Default)]
struct PlanState {
    next_id: u64,
    pending: BTreeMap<u64, PendingPlan>,
}

struct FirewallInner {
    instance: u64,
    kind: FirewallBackendKind,
    runner: Arc<dyn CommandRunner>,
    audit: Arc<AuditLog>,
    clock: Arc<dyn Clock>,
    plan_ttl: Duration,
    plans: Mutex<PlanState>,
}

/// A firewalld or UFW adapter with two-step, single-use mutations.
#[derive(Clone)]
pub struct Firewall {
    inner: Arc<FirewallInner>,
}

impl Firewall {
    pub fn new(kind: FirewallBackendKind) -> Self {
        Self::build(
            kind,
            Arc::new(SystemRunner),
            Arc::new(AuditLog::new()),
            Arc::new(SystemClock),
            FIREWALL_PLAN_TTL,
        )
    }

    pub fn with_runner(kind: FirewallBackendKind, runner: Arc<dyn CommandRunner>) -> Self {
        Self::build(
            kind,
            runner,
            Arc::new(AuditLog::new()),
            Arc::new(SystemClock),
            FIREWALL_PLAN_TTL,
        )
    }

    /// Detects firewalld first, then UFW, using read-only state probes.
    pub fn detect() -> Result<Self, Error> {
        Self::detect_with_runner(Arc::new(SystemRunner))
    }

    pub fn detect_with_runner(runner: Arc<dyn CommandRunner>) -> Result<Self, Error> {
        let never = || false;
        if runner
            .run(
                "firewall-cmd",
                &["--state"],
                DEFAULT_COMMAND_TIMEOUT,
                &never,
            )
            .is_ok()
        {
            return Ok(Self::with_runner(FirewallBackendKind::Firewalld, runner));
        }
        if runner
            .run("ufw", &["status"], DEFAULT_COMMAND_TIMEOUT, &never)
            .is_ok()
        {
            return Ok(Self::with_runner(FirewallBackendKind::Ufw, runner));
        }
        Err(Error::Unsupported)
    }

    fn build(
        kind: FirewallBackendKind,
        runner: Arc<dyn CommandRunner>,
        audit: Arc<AuditLog>,
        clock: Arc<dyn Clock>,
        plan_ttl: Duration,
    ) -> Self {
        Self {
            inner: Arc::new(FirewallInner {
                instance: NEXT_INSTANCE.fetch_add(1, Ordering::Relaxed),
                kind,
                runner,
                audit,
                clock,
                plan_ttl,
                plans: Mutex::new(PlanState::default()),
            }),
        }
    }

    #[cfg(test)]
    fn with_clock(
        kind: FirewallBackendKind,
        runner: Arc<dyn CommandRunner>,
        audit: Arc<AuditLog>,
        clock: Arc<dyn Clock>,
        plan_ttl: Duration,
    ) -> Self {
        assert!((MIN_PLAN_TTL..=MAX_PLAN_TTL).contains(&plan_ttl));
        Self::build(kind, runner, audit, clock, plan_ttl)
    }

    pub const fn backend(&self) -> FirewallBackendKind {
        self.inner.kind
    }

    pub fn audit(&self) -> &AuditLog {
        &self.inner.audit
    }

    pub const fn capabilities(&self) -> FirewallCapabilities {
        FirewallCapabilities {
            allow: true,
            deny: matches!(self.inner.kind, FirewallBackendKind::Ufw),
            services: true,
            persistent: matches!(self.inner.kind, FirewallBackendKind::Firewalld),
        }
    }

    pub fn pending_plans(&self) -> usize {
        lock(&self.inner.plans).pending.len()
    }

    pub fn status(&self, request: RequestContext<'_>) -> Result<FirewallStatus, Error> {
        request.check()?;
        let status = match self.inner.kind {
            FirewallBackendKind::Firewalld => self.firewalld_status(request)?,
            FirewallBackendKind::Ufw => self.ufw_status(request)?,
        };
        request.check()?;
        Ok(status)
    }

    /// Captures a rule change as an exact command plan. No command runs here.
    pub fn preview(
        &self,
        request: RequestContext<'_>,
        change: FirewallChange,
    ) -> Result<FirewallPlan, Error> {
        request.check()?;
        if matches!(self.inner.kind, FirewallBackendKind::Firewalld)
            && matches!(change.rule().action(), FirewallAction::Deny)
        {
            self.refuse(request.owner(), &change, "unsupported");
            return Err(Error::Unsupported);
        }

        let commands = self.commands_for(&change);
        let effect = self.effect_for(&change);
        let signature = plan_signature(self.inner.kind, &change, &commands);
        let now = self.inner.clock.instant();
        let expires = now
            .checked_add(self.inner.plan_ttl)
            .ok_or(Error::ResourceExhausted)?;
        let id = {
            let mut state = lock(&self.inner.plans);
            state.pending.retain(|_, pending| pending.expires > now);
            if state.pending.len() >= MAX_FIREWALL_PLANS {
                return Err(Error::ResourceExhausted);
            }
            state.next_id = state
                .next_id
                .checked_add(1)
                .ok_or(Error::ResourceExhausted)?;
            let id = state.next_id;
            state.pending.insert(
                id,
                PendingPlan {
                    owner: request.owner(),
                    expires,
                    signature,
                },
            );
            id
        };

        let plan = FirewallPlan {
            instance: self.inner.instance,
            id,
            owner: request.owner(),
            backend: self.inner.kind,
            change,
            commands,
            effect,
            created_at: self.inner.clock.system_time(),
            expires_at: self.inner.clock.system_time() + self.inner.plan_ttl,
            expires,
            signature,
        };
        self.inner.audit.record(
            plan.owner,
            AuditCategory::Firewall,
            "firewall.preview",
            "planned",
            Some(plan.detail()),
        );
        Ok(plan)
    }

    /// Executes a plan exactly once, after the operator has confirmed it.
    pub fn apply(
        &self,
        request: RequestContext<'_>,
        plan: FirewallPlan,
    ) -> Result<FirewallApplied, Error> {
        request.check()?;
        if plan.owner != request.owner() {
            self.inner.audit.record(
                request.owner(),
                AuditCategory::Firewall,
                "firewall.refused",
                "foreign_plan",
                Some(plan.detail()),
            );
            return Err(Error::PermissionDenied);
        }
        if plan.instance != self.inner.instance {
            self.inner.audit.record(
                request.owner(),
                AuditCategory::Firewall,
                "firewall.refused",
                "foreign_plan",
                Some(plan.detail()),
            );
            return Err(Error::InvalidInput);
        }
        if plan.backend != self.inner.kind {
            self.inner.audit.record(
                request.owner(),
                AuditCategory::Firewall,
                "firewall.refused",
                "foreign_backend",
                Some(plan.detail()),
            );
            return Err(Error::InvalidInput);
        }

        let now = self.inner.clock.instant();
        let check = {
            let mut state = lock(&self.inner.plans);
            let pending = state
                .pending
                .get(&plan.id)
                .map(|pending| (pending.owner, pending.signature, pending.expires));
            match pending {
                Some((owner, signature, expires))
                    if owner == plan.owner
                        && signature == plan.signature
                        && expires > now =>
                {
                    state.pending.remove(&plan.id);
                    PlanCheck::Ready
                }
                Some((_, _, expires)) if expires <= now => {
                    state.pending.remove(&plan.id);
                    PlanCheck::Expired
                }
                _ => {
                    state.pending.remove(&plan.id);
                    PlanCheck::Invalid
                }
            }
        };
        match check {
            PlanCheck::Ready => {}
            PlanCheck::Expired => {
                self.inner.audit.record(
                    request.owner(),
                    AuditCategory::Firewall,
                    "firewall.apply",
                    Error::DeadlineExceeded.code(),
                    Some(plan.detail()),
                );
                return Err(Error::DeadlineExceeded);
            }
            PlanCheck::Invalid => {
                self.inner.audit.record(
                    request.owner(),
                    AuditCategory::Firewall,
                    "firewall.apply",
                    Error::InvalidInput.code(),
                    Some(plan.detail()),
                );
                return Err(Error::InvalidInput);
            }
        }

        let Some((first, rest)) = plan.commands.split_first() else {
            self.inner.audit.record(
                request.owner(),
                AuditCategory::Firewall,
                "firewall.apply",
                Error::Internal.code(),
                Some(plan.detail()),
            );
            return Err(Error::Internal);
        };

        let mut completed = 0;
        for command in std::iter::once(first).chain(rest.iter()) {
            if let Err(error) = request.check() {
                let outcome = if completed > 0 {
                    Error::OutcomeUnknown
                } else {
                    error
                };
                self.inner.audit.record(
                    request.owner(),
                    AuditCategory::Firewall,
                    "firewall.apply",
                    outcome.code(),
                    Some(plan.detail()),
                );
                return Err(outcome);
            }
            let cancelled = || request.check().is_err();
            let Some((program, arguments)) = command.split_first() else {
                self.inner.audit.record(
                    request.owner(),
                    AuditCategory::Firewall,
                    "firewall.apply",
                    Error::Internal.code(),
                    Some(plan.detail()),
                );
                return Err(Error::Internal);
            };
            let arguments = arguments.iter().map(String::as_str).collect::<Vec<&str>>();
            match self.inner.runner.run(
                program,
                &arguments,
                DEFAULT_COMMAND_TIMEOUT,
                &cancelled,
            ) {
                Ok(output) if output.succeeded() => completed += 1,
                Ok(output) => {
                    let mut error = if output.permission_denied() {
                        Error::PermissionDenied
                    } else {
                        Error::Unavailable
                    };
                    if completed > 0 {
                        error = Error::OutcomeUnknown;
                    }
                    self.inner.audit.record(
                        request.owner(),
                        AuditCategory::Firewall,
                        "firewall.apply",
                        error.code(),
                        Some(plan.detail()),
                    );
                    return Err(error);
                }
                Err(Error::Cancelled) | Err(Error::DeadlineExceeded) if completed > 0 => {
                    self.inner.audit.record(
                        request.owner(),
                        AuditCategory::Firewall,
                        "firewall.apply",
                        Error::OutcomeUnknown.code(),
                        Some(plan.detail()),
                    );
                    return Err(Error::OutcomeUnknown);
                }
                Err(error) => {
                    self.inner.audit.record(
                        request.owner(),
                        AuditCategory::Firewall,
                        "firewall.apply",
                        error.code(),
                        Some(plan.detail()),
                    );
                    return Err(error);
                }
            }
        }

        self.inner.audit.record(
            request.owner(),
            AuditCategory::Firewall,
            "firewall.apply",
            "applied",
            Some(plan.detail()),
        );
        Ok(FirewallApplied {
            plan_id: plan.id,
            backend: self.inner.kind,
            change: plan.change,
            steps: completed,
        })
    }

    fn refuse(&self, owner: Owner, change: &FirewallChange, outcome: &'static str) {
        self.inner.audit.record(
            owner,
            AuditCategory::Firewall,
            "firewall.refused",
            outcome,
            Some(change.describe()),
        );
    }

    fn run(
        &self,
        program: &str,
        arguments: &[&str],
        cancelled: &(dyn Fn() -> bool + Sync),
    ) -> Result<CommandOutput, Error> {
        self.inner
            .runner
            .run(program, arguments, DEFAULT_COMMAND_TIMEOUT, cancelled)
    }

    fn firewalld_status(&self, request: RequestContext<'_>) -> Result<FirewallStatus, Error> {
        let cancelled = || request.check().is_err();
        let state = self.run("firewall-cmd", &["--state"], &cancelled)?;
        let text = state.stdout.trim();
        if text == "running" {
            let ports = self.run("firewall-cmd", &["--list-ports"], &cancelled)?;
            let services = self.run("firewall-cmd", &["--list-services"], &cancelled)?;
            let ports = require_success(ports)?;
            let services = require_success(services)?;
            return Ok(FirewallStatus {
                backend: FirewallBackendKind::Firewalld,
                enabled: true,
                rules: firewalld_rules(&ports.stdout, &services.stdout),
                detail: None,
            });
        }
        if text == "not running" {
            return Ok(FirewallStatus {
                backend: FirewallBackendKind::Firewalld,
                enabled: false,
                rules: BoundedList::empty(),
                detail: Some("firewalld is not running".to_string()),
            });
        }
        if state.permission_denied() {
            return Err(Error::PermissionDenied);
        }
        Err(Error::Unavailable)
    }

    fn ufw_status(&self, request: RequestContext<'_>) -> Result<FirewallStatus, Error> {
        let cancelled = || request.check().is_err();
        let output = self.run("ufw", &["status"], &cancelled)?;
        let output = require_success(output)?;
        if output
            .stdout
            .lines()
            .any(|line| line.trim().eq_ignore_ascii_case("status: active"))
        {
            return Ok(FirewallStatus {
                backend: FirewallBackendKind::Ufw,
                enabled: true,
                rules: ufw_rules(&output.stdout),
                detail: None,
            });
        }
        if output
            .stdout
            .lines()
            .any(|line| line.trim().eq_ignore_ascii_case("status: inactive"))
        {
            return Ok(FirewallStatus {
                backend: FirewallBackendKind::Ufw,
                enabled: false,
                rules: BoundedList::empty(),
                detail: Some("ufw is inactive".to_string()),
            });
        }
        Err(Error::Unavailable)
    }

    fn commands_for(&self, change: &FirewallChange) -> Vec<Vec<String>> {
        let spec = change.rule().spec();
        let action = change.rule().action().code();
        match self.inner.kind {
            FirewallBackendKind::Firewalld => {
                let flag = match (change.kind(), change.rule().kind()) {
                    (FirewallChangeKind::Apply, FirewallRuleKind::Port { .. }) => "--add-port",
                    (FirewallChangeKind::Apply, FirewallRuleKind::Service { .. }) => {
                        "--add-service"
                    }
                    (FirewallChangeKind::Remove, FirewallRuleKind::Port { .. }) => {
                        "--remove-port"
                    }
                    (FirewallChangeKind::Remove, FirewallRuleKind::Service { .. }) => {
                        "--remove-service"
                    }
                };
                let assignment = format!("{flag}={spec}");
                vec![
                    argv(&["firewall-cmd", "--permanent", assignment.as_str()]),
                    argv(&["firewall-cmd", "--reload"]),
                ]
            }
            FirewallBackendKind::Ufw => match change.kind() {
                FirewallChangeKind::Apply => vec![argv(&["ufw", action, spec.as_str()])],
                FirewallChangeKind::Remove => {
                    vec![argv(&["ufw", "delete", action, spec.as_str()])]
                }
            },
        }
    }

    fn effect_for(&self, change: &FirewallChange) -> String {
        let action = change.rule().action().code();
        match self.inner.kind {
            FirewallBackendKind::Firewalld => match (change.kind(), change.rule().kind()) {
                (FirewallChangeKind::Apply, FirewallRuleKind::Port { port, protocol }) => {
                    format!(
                        "Allow inbound {} port {port} through firewalld in the default zone permanently, then reload firewalld. The reload discards runtime-only rules.",
                        protocol.code().to_ascii_uppercase()
                    )
                }
                (FirewallChangeKind::Apply, FirewallRuleKind::Service { name }) => {
                    format!(
                        "Allow inbound service {name} through firewalld in the default zone permanently, then reload firewalld. The reload discards runtime-only rules."
                    )
                }
                (FirewallChangeKind::Remove, FirewallRuleKind::Port { port, protocol }) => {
                    format!(
                        "Remove the permanent allow rule for {} port {port} from firewalld's default zone, then reload firewalld. The reload discards runtime-only rules.",
                        protocol.code().to_ascii_uppercase()
                    )
                }
                (FirewallChangeKind::Remove, FirewallRuleKind::Service { name }) => {
                    format!(
                        "Remove the permanent allow rule for service {name} from firewalld's default zone, then reload firewalld. The reload discards runtime-only rules."
                    )
                }
            },
            FirewallBackendKind::Ufw => match (change.kind(), change.rule().kind()) {
                (FirewallChangeKind::Apply, FirewallRuleKind::Port { port, protocol }) => {
                    format!(
                        "{action_cap} inbound {} port {port} with UFW.",
                        protocol.code().to_ascii_uppercase(),
                        action_cap = capitalize(action)
                    )
                }
                (FirewallChangeKind::Apply, FirewallRuleKind::Service { name }) => {
                    format!(
                        "{action_cap} inbound service {name} with UFW.",
                        action_cap = capitalize(action)
                    )
                }
                (FirewallChangeKind::Remove, FirewallRuleKind::Port { port, protocol }) => {
                    format!(
                        "Delete the UFW {action} rule for {} port {port}.",
                        protocol.code().to_ascii_uppercase()
                    )
                }
                (FirewallChangeKind::Remove, FirewallRuleKind::Service { name }) => {
                    format!("Delete the UFW {action} rule for service {name}.")
                }
            },
        }
    }
}

fn capitalize(value: &str) -> String {
    let mut characters = value.chars();
    match characters.next() {
        Some(first) => first.to_uppercase().collect::<String>() + characters.as_str(),
        None => String::new(),
    }
}

fn argv(parts: &[&str]) -> Vec<String> {
    parts.iter().map(|part| (*part).to_string()).collect()
}

fn plan_signature(
    kind: FirewallBackendKind,
    change: &FirewallChange,
    commands: &[Vec<String>],
) -> u64 {
    let mut hasher = DefaultHasher::new();
    kind.code().hash(&mut hasher);
    change.kind().code().hash(&mut hasher);
    change.rule().action().code().hash(&mut hasher);
    change.rule().spec().hash(&mut hasher);
    commands.hash(&mut hasher);
    hasher.finish()
}

fn require_success(output: CommandOutput) -> Result<CommandOutput, Error> {
    if output.succeeded() {
        Ok(output)
    } else if output.permission_denied() {
        Err(Error::PermissionDenied)
    } else {
        Err(Error::Unavailable)
    }
}

fn firewalld_rules(ports: &str, services: &str) -> BoundedList<FirewallRuleView> {
    let mut items = Vec::new();
    for port in ports.split_whitespace() {
        items.push(FirewallRuleView {
            rule: bounded_text(port, 64),
            action: "allow".to_string(),
            source: "default zone".to_string(),
        });
    }
    for service in services.split_whitespace() {
        items.push(FirewallRuleView {
            rule: bounded_text(service, 64),
            action: "allow".to_string(),
            source: "default zone".to_string(),
        });
    }
    let omitted = items.len().saturating_sub(MAX_FIREWALL_RULES);
    items.truncate(MAX_FIREWALL_RULES);
    BoundedList::new(items, omitted)
}

fn ufw_rules(text: &str) -> BoundedList<FirewallRuleView> {
    let mut items = Vec::new();
    for line in text.lines() {
        let trimmed = line.trim();
        if trimmed.is_empty()
            || trimmed.starts_with("Status:")
            || trimmed.starts_with("Logging:")
            || trimmed.starts_with("Default:")
            || trimmed.starts_with("New profiles:")
            || trimmed.starts_with("To ")
            || trimmed.starts_with("---")
            || trimmed.starts_with("IPv4")
            || trimmed.starts_with("IPv6")
        {
            continue;
        }
        let mut parts = line.split_whitespace();
        let Some(rule) = parts.next() else {
            continue;
        };
        if rule == "To" || rule == "--" {
            continue;
        }
        let Some(action) = parts.next() else {
            continue;
        };
        let rest = parts.collect::<Vec<_>>();
        let (action, source_start) = match rest.first().copied() {
            Some("IN") | Some("OUT") | Some("FWD") => {
                (format!("{action} {}", rest[0]), 1)
            }
            _ => (action.to_string(), 0),
        };
        let source = rest[source_start..].join(" ");
        items.push(FirewallRuleView {
            rule: bounded_text(rule, 64),
            action: bounded_text(&action, 32),
            source: bounded_text(&source, 128),
        });
    }
    let omitted = items.len().saturating_sub(MAX_FIREWALL_RULES);
    items.truncate(MAX_FIREWALL_RULES);
    BoundedList::new(items, omitted)
}

enum PlanCheck {
    Ready,
    Expired,
    Invalid,
}

/// A preview of one firewall mutation, including its exact command vector.
#[derive(Debug)]
pub struct FirewallPlan {
    instance: u64,
    id: u64,
    owner: Owner,
    backend: FirewallBackendKind,
    change: FirewallChange,
    commands: Vec<Vec<String>>,
    effect: String,
    created_at: SystemTime,
    expires_at: SystemTime,
    expires: Instant,
    signature: u64,
}

impl FirewallPlan {
    pub const fn id(&self) -> u64 {
        self.id
    }

    pub const fn owner(&self) -> Owner {
        self.owner
    }

    pub const fn backend(&self) -> FirewallBackendKind {
        self.backend
    }

    pub const fn change(&self) -> &FirewallChange {
        &self.change
    }

    pub fn commands(&self) -> &[Vec<String>] {
        &self.commands
    }

    pub fn effect(&self) -> &str {
        &self.effect
    }

    pub const fn created_at(&self) -> SystemTime {
        self.created_at
    }

    pub const fn expires_at(&self) -> SystemTime {
        self.expires_at
    }

    pub fn is_expired(&self, now: SystemTime) -> bool {
        now >= self.expires_at
    }

    fn detail(&self) -> String {
        format!("#{} {}", self.id, self.change.describe())
    }
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub struct FirewallApplied {
    pub plan_id: u64,
    pub backend: FirewallBackendKind,
    pub change: FirewallChange,
    pub steps: usize,
}

#[cfg(test)]
mod tests {
    use std::{
        collections::VecDeque,
        sync::{Arc, Mutex},
    };

    use termera_domain::{TenantId, UserId};

    use super::*;
    use crate::clock::ManualClock;

    fn owner(user: u128) -> Owner {
        Owner {
            tenant_id: TenantId::new(1).unwrap(),
            user_id: UserId::new(user).unwrap(),
        }
    }

    fn ok_output(stdout: &str) -> CommandOutput {
        CommandOutput {
            stdout: stdout.to_string(),
            stderr: String::new(),
            status: Some(0),
            output_truncated: false,
        }
    }

    fn failed_output(stderr: &str) -> CommandOutput {
        CommandOutput {
            stdout: String::new(),
            stderr: stderr.to_string(),
            status: Some(1),
            output_truncated: false,
        }
    }

    #[derive(Default)]
    struct FakeRunner {
        calls: Mutex<Vec<(String, Vec<String>)>>,
        responses: Mutex<VecDeque<Result<CommandOutput, Error>>>,
    }

    impl FakeRunner {
        fn new(responses: Vec<Result<CommandOutput, Error>>) -> Arc<Self> {
            Arc::new(Self {
                calls: Mutex::new(Vec::new()),
                responses: Mutex::new(responses.into()),
            })
        }

        fn calls(&self) -> Vec<(String, Vec<String>)> {
            lock(&self.calls).clone()
        }
    }

    impl CommandRunner for FakeRunner {
        fn run(
            &self,
            program: &str,
            arguments: &[&str],
            _timeout: Duration,
            _cancelled: &(dyn Fn() -> bool + Sync),
        ) -> Result<CommandOutput, Error> {
            lock(&self.calls).push((
                program.to_string(),
                arguments.iter().map(|value| (*value).to_string()).collect(),
            ));
            lock(&self.responses)
                .pop_front()
                .unwrap_or_else(|| Ok(ok_output("")))
        }
    }

    struct Fixture {
        firewall: Firewall,
        runner: Arc<FakeRunner>,
        audit: Arc<AuditLog>,
        clock: Arc<ManualClock>,
    }

    fn fixture(
        kind: FirewallBackendKind,
        responses: Vec<Result<CommandOutput, Error>>,
    ) -> Fixture {
        let runner = FakeRunner::new(responses);
        let audit = Arc::new(AuditLog::new());
        let clock = Arc::new(ManualClock::new());
        let firewall = Firewall::with_clock(
            kind,
            runner.clone(),
            audit.clone(),
            clock.clone(),
            FIREWALL_PLAN_TTL,
        );
        Fixture {
            firewall,
            runner,
            audit,
            clock,
        }
    }

    fn rule() -> FirewallRule {
        FirewallRule::port(FirewallAction::Allow, 8080, FirewallProtocol::Tcp).unwrap()
    }

    #[test]
    fn service_rules_reject_option_like_names() {
        assert_eq!(
            FirewallRule::service(FirewallAction::Allow, "--dry-run"),
            Err(Error::InvalidInput)
        );
        assert_eq!(
            FirewallRule::service(FirewallAction::Allow, "bad name"),
            Err(Error::InvalidInput)
        );
        assert_eq!(
            FirewallRule::service(FirewallAction::Allow, "ssh"),
            Ok(FirewallRule {
                action: FirewallAction::Allow,
                kind: FirewallRuleKind::Service {
                    name: "ssh".to_string()
                },
            })
        );
        assert_eq!(
            FirewallRule::port(FirewallAction::Allow, 0, FirewallProtocol::Tcp),
            Err(Error::InvalidInput)
        );
    }

    #[test]
    fn firewalld_preview_is_exact_and_runs_nothing() {
        let fixture = fixture(FirewallBackendKind::Firewalld, Vec::new());
        let never = || false;
        let request = RequestContext::new(
            owner(1),
            Instant::now() + Duration::from_secs(5),
            &never,
        );
        let plan = fixture
            .firewall
            .preview(request, FirewallChange::apply(rule()))
            .unwrap();
        assert_eq!(plan.id(), 1);
        assert_eq!(plan.backend(), FirewallBackendKind::Firewalld);
        assert_eq!(
            plan.commands().to_vec(),
            vec![
                vec![
                    "firewall-cmd".to_string(),
                    "--permanent".to_string(),
                    "--add-port=8080/tcp".to_string()
                ],
                vec!["firewall-cmd".to_string(), "--reload".to_string()]
            ]
        );
        assert!(plan.effect().contains("8080"));
        assert!(plan.effect().contains("TCP"));
        assert!(plan.effect().contains("default zone"));
        assert!(plan.effect().contains("reload"));
        assert!(fixture.runner.calls().is_empty());
        assert_eq!(fixture.firewall.pending_plans(), 1);
        assert_eq!(fixture.audit.entries(owner(1), 0).len(), 1);
    }

    #[test]
    fn firewalld_apply_runs_the_previewed_commands_once() {
        let fixture = fixture(FirewallBackendKind::Firewalld, Vec::new());
        let never = || false;
        let request = RequestContext::new(
            owner(1),
            Instant::now() + Duration::from_secs(5),
            &never,
        );
        let plan = fixture
            .firewall
            .preview(request, FirewallChange::apply(rule()))
            .unwrap();
        let applied = fixture.firewall.apply(request, plan).unwrap();
        assert_eq!(applied.steps, 2);
        assert_eq!(
            fixture.runner.calls(),
            vec![
                (
                    "firewall-cmd".to_string(),
                    vec!["--permanent".to_string(), "--add-port=8080/tcp".to_string()]
                ),
                ("firewall-cmd".to_string(), vec!["--reload".to_string()])
            ]
        );
        assert_eq!(fixture.firewall.pending_plans(), 0);
        let entries = fixture.audit.entries(owner(1), 0);
        assert_eq!(entries.len(), 2);
        assert_eq!(entries[1].action(), "firewall.apply");
        assert_eq!(entries[1].outcome(), "applied");
    }

    #[test]
    fn a_plan_is_bound_to_its_owner() {
        let fixture = fixture(FirewallBackendKind::Firewalld, Vec::new());
        let never = || false;
        let first = RequestContext::new(
            owner(1),
            Instant::now() + Duration::from_secs(5),
            &never,
        );
        let second = RequestContext::new(
            owner(2),
            Instant::now() + Duration::from_secs(5),
            &never,
        );
        let plan = fixture
            .firewall
            .preview(first, FirewallChange::apply(rule()))
            .unwrap();
        assert!(matches!(
            fixture.firewall.apply(second, plan),
            Err(Error::PermissionDenied)
        ));
        assert!(fixture.runner.calls().is_empty());
        assert_eq!(fixture.firewall.pending_plans(), 1);
        assert_eq!(
            fixture.audit.entries(owner(2), 0)[0].outcome(),
            "foreign_plan"
        );
    }

    #[test]
    fn a_plan_from_another_instance_is_rejected() {
        let first = fixture(FirewallBackendKind::Firewalld, Vec::new());
        let second = fixture(FirewallBackendKind::Firewalld, Vec::new());
        let never = || false;
        let request = RequestContext::new(
            owner(1),
            Instant::now() + Duration::from_secs(5),
            &never,
        );
        let plan = first
            .firewall
            .preview(request, FirewallChange::apply(rule()))
            .unwrap();
        assert!(matches!(
            second.firewall.apply(request, plan),
            Err(Error::InvalidInput)
        ));
        assert!(second.runner.calls().is_empty());
    }

    #[test]
    fn expired_plans_are_refused_without_running_commands() {
        let fixture = fixture(FirewallBackendKind::Firewalld, Vec::new());
        let never = || false;
        let request = RequestContext::new(
            owner(1),
            Instant::now() + Duration::from_secs(5),
            &never,
        );
        let plan = fixture
            .firewall
            .preview(request, FirewallChange::apply(rule()))
            .unwrap();
        fixture.clock.advance(FIREWALL_PLAN_TTL + Duration::from_secs(1));
        assert!(plan.is_expired(fixture.clock.system_time()));
        assert!(matches!(
            fixture.firewall.apply(request, plan),
            Err(Error::DeadlineExceeded)
        ));
        assert!(fixture.runner.calls().is_empty());
        assert_eq!(fixture.firewall.pending_plans(), 0);
    }

    #[test]
    fn firewalld_deny_is_unsupported_before_a_plan_exists() {
        let fixture = fixture(FirewallBackendKind::Firewalld, Vec::new());
        let never = || false;
        let request = RequestContext::new(
            owner(1),
            Instant::now() + Duration::from_secs(5),
            &never,
        );
        let deny = FirewallRule::port(FirewallAction::Deny, 8080, FirewallProtocol::Tcp).unwrap();
        assert!(matches!(
            fixture
                .firewall
                .preview(request, FirewallChange::apply(deny)),
            Err(Error::Unsupported)
        ));
        assert_eq!(fixture.firewall.pending_plans(), 0);
        assert!(fixture.runner.calls().is_empty());
        assert_eq!(fixture.audit.entries(owner(1), 0)[0].outcome(), "unsupported");
    }

    #[test]
    fn ufw_commands_cover_allow_deny_and_delete() {
        let never = || false;
        let request = RequestContext::new(
            owner(1),
            Instant::now() + Duration::from_secs(5),
            &never,
        );
        for (change, expected) in [
            (
                FirewallChange::apply(rule()),
                vec!["ufw", "allow", "8080/tcp"],
            ),
            (
                FirewallChange::apply(
                    FirewallRule::port(FirewallAction::Deny, 8080, FirewallProtocol::Tcp)
                        .unwrap(),
                ),
                vec!["ufw", "deny", "8080/tcp"],
            ),
            (
                FirewallChange::remove(rule()),
                vec!["ufw", "delete", "allow", "8080/tcp"],
            ),
        ] {
            let fixture = fixture(FirewallBackendKind::Ufw, Vec::new());
            let plan = fixture.firewall.preview(request, change).unwrap();
            assert_eq!(
                plan.commands().to_vec(),
                vec![expected
                    .iter()
                    .map(|value| (*value).to_string())
                    .collect::<Vec<String>>()]
            );
            assert!(fixture.runner.calls().is_empty());
        }

        let fixture = fixture(FirewallBackendKind::Ufw, Vec::new());
        let service = FirewallRule::service(FirewallAction::Allow, "ssh").unwrap();
        let plan = fixture
            .firewall
            .preview(request, FirewallChange::remove(service))
            .unwrap();
        assert_eq!(
            plan.commands().to_vec(),
            vec![vec![
                "ufw".to_string(),
                "delete".to_string(),
                "allow".to_string(),
                "ssh".to_string()
            ]]
        );
    }

    #[test]
    fn permission_and_partial_failures_are_reported_and_audited() {
        let denied = fixture(
            FirewallBackendKind::Firewalld,
            vec![Ok(failed_output("ERROR: You must be root to run this command"))],
        );
        let never = || false;
        let request = RequestContext::new(
            owner(1),
            Instant::now() + Duration::from_secs(5),
            &never,
        );
        let plan = denied
            .firewall
            .preview(request, FirewallChange::apply(rule()))
            .unwrap();
        assert!(matches!(
            denied.firewall.apply(request, plan),
            Err(Error::PermissionDenied)
        ));
        assert_eq!(
            denied.audit.entries(owner(1), 0)[1].outcome(),
            "permission_denied"
        );

        let partial = fixture(
            FirewallBackendKind::Firewalld,
            vec![
                Ok(ok_output("")),
                Ok(failed_output("ERROR: reload failed")),
            ],
        );
        let plan = partial
            .firewall
            .preview(request, FirewallChange::apply(rule()))
            .unwrap();
        assert!(matches!(
            partial.firewall.apply(request, plan),
            Err(Error::OutcomeUnknown)
        ));
        assert_eq!(
            partial.audit.entries(owner(1), 0)[1].outcome(),
            "outcome_unknown"
        );
        assert_eq!(partial.runner.calls().len(), 2);
    }

    #[test]
    fn cancellation_before_apply_runs_nothing() {
        let fixture = fixture(FirewallBackendKind::Firewalld, Vec::new());
        let never = || false;
        let request = RequestContext::new(
            owner(1),
            Instant::now() + Duration::from_secs(5),
            &never,
        );
        let plan = fixture
            .firewall
            .preview(request, FirewallChange::apply(rule()))
            .unwrap();
        let cancelled = || true;
        let request = RequestContext::new(
            owner(1),
            Instant::now() + Duration::from_secs(5),
            &cancelled,
        );
        assert!(matches!(
            fixture.firewall.apply(request, plan),
            Err(Error::Cancelled)
        ));
        assert!(fixture.runner.calls().is_empty());
    }

    #[test]
    fn firewalld_status_parses_running_ports_and_services() {
        let fixture = fixture(
            FirewallBackendKind::Firewalld,
            vec![
                Ok(ok_output("running\n")),
                Ok(ok_output("8080/tcp 53/udp\n")),
                Ok(ok_output("ssh dhcpv6-client\n")),
            ],
        );
        let never = || false;
        let request = RequestContext::new(
            owner(1),
            Instant::now() + Duration::from_secs(5),
            &never,
        );
        let status = fixture.firewall.status(request).unwrap();
        assert!(status.enabled);
        assert_eq!(status.rules.len(), 4);
        assert_eq!(status.rules.items()[0].rule, "8080/tcp");
        assert_eq!(status.rules.items()[2].rule, "ssh");
        assert_eq!(
            fixture.runner.calls(),
            vec![
                ("firewall-cmd".to_string(), vec!["--state".to_string()]),
                ("firewall-cmd".to_string(), vec!["--list-ports".to_string()]),
                (
                    "firewall-cmd".to_string(),
                    vec!["--list-services".to_string()]
                )
            ]
        );
    }

    #[test]
    fn firewalld_status_reports_a_stopped_service() {
        let fixture = fixture(
            FirewallBackendKind::Firewalld,
            vec![Ok(CommandOutput {
                stdout: "not running\n".to_string(),
                stderr: String::new(),
                status: Some(252),
                output_truncated: false,
            })],
        );
        let never = || false;
        let request = RequestContext::new(
            owner(1),
            Instant::now() + Duration::from_secs(5),
            &never,
        );
        let status = fixture.firewall.status(request).unwrap();
        assert!(!status.enabled);
        assert!(status.rules.is_empty());
        assert_eq!(status.detail.as_deref(), Some("firewalld is not running"));
    }

    #[test]
    fn ufw_status_parses_directions_and_sources() {
        let text = "Status: active\nLogging: on (low)\nDefault: deny (incoming), allow (outgoing), disabled (routed)\nNew profiles: skip\n\nTo                         Action      From\n--                         ------      ----\n22/tcp                     ALLOW IN    Anywhere\n8080/tcp                   ALLOW       192.0.2.0/24\n53/udp                     DENY        2001:db8::/32\nOpenSSH                    ALLOW IN    Anywhere\n";
        let rules = ufw_rules(text);
        assert_eq!(rules.len(), 4);
        assert_eq!(rules.items()[0].rule, "22/tcp");
        assert_eq!(rules.items()[0].action, "ALLOW IN");
        assert_eq!(rules.items()[0].source, "Anywhere");
        assert_eq!(rules.items()[1].source, "192.0.2.0/24");
        assert_eq!(rules.items()[2].action, "DENY");
        assert_eq!(rules.items()[3].rule, "OpenSSH");
    }

    #[test]
    fn ufw_status_reports_inactive() {
        let fixture = fixture(
            FirewallBackendKind::Ufw,
            vec![Ok(ok_output("Status: inactive\n"))],
        );
        let never = || false;
        let request = RequestContext::new(
            owner(1),
            Instant::now() + Duration::from_secs(5),
            &never,
        );
        let status = fixture.firewall.status(request).unwrap();
        assert!(!status.enabled);
        assert!(status.rules.is_empty());
        assert_eq!(status.detail.as_deref(), Some("ufw is inactive"));
    }

    #[test]
    fn detection_prefers_firewalld_and_falls_back_to_ufw() {
        let firewalld = FakeRunner::new(vec![Ok(ok_output("running\n"))]);
        let detected = Firewall::detect_with_runner(firewalld).unwrap();
        assert_eq!(detected.backend(), FirewallBackendKind::Firewalld);

        let ufw = FakeRunner::new(vec![
            Err(Error::Unsupported),
            Ok(ok_output("Status: inactive\n")),
        ]);
        let detected = Firewall::detect_with_runner(ufw).unwrap();
        assert_eq!(detected.backend(), FirewallBackendKind::Ufw);

        let none = FakeRunner::new(vec![Err(Error::Unsupported), Err(Error::Unsupported)]);
        assert!(matches!(
            Firewall::detect_with_runner(none),
            Err(Error::Unsupported)
        ));
    }

    #[test]
    fn plans_are_bounded_and_expired_plans_are_purged() {
        let fixture = fixture(FirewallBackendKind::Firewalld, Vec::new());
        let never = || false;
        let request = RequestContext::new(
            owner(1),
            Instant::now() + Duration::from_secs(5),
            &never,
        );
        for _ in 0..MAX_FIREWALL_PLANS {
            fixture
                .firewall
                .preview(request, FirewallChange::apply(rule()))
                .unwrap();
        }
        assert!(matches!(
            fixture
                .firewall
                .preview(request, FirewallChange::apply(rule())),
            Err(Error::ResourceExhausted)
        ));
        fixture.clock.advance(FIREWALL_PLAN_TTL + Duration::from_secs(1));
        fixture
            .firewall
            .preview(request, FirewallChange::apply(rule()))
            .unwrap();
        assert_eq!(fixture.firewall.pending_plans(), 1);
    }

    #[test]
    fn capabilities_and_platform_gating_are_explicit() {
        let firewalld = Firewall::new(FirewallBackendKind::Firewalld);
        let ufw = Firewall::new(FirewallBackendKind::Ufw);
        assert!(!firewalld.capabilities().deny);
        assert!(ufw.capabilities().deny);
        assert!(firewalld.capabilities().persistent);
        assert!(!ufw.capabilities().persistent);
        assert_eq!(
            FirewallBackendKind::Firewalld.supported_on(HostPlatform::Linux),
            HostPlatform::Linux.supports_firewall()
        );
        assert_eq!(
            FirewallBackendKind::Ufw.supported_on(HostPlatform::Macos),
            HostPlatform::Macos.supports_firewall()
        );
    }

    #[test]
    fn plan_expiry_uses_the_manual_clock() {
        let fixture = fixture(FirewallBackendKind::Firewalld, Vec::new());
        let never = || false;
        let request = RequestContext::new(
            owner(1),
            Instant::now() + Duration::from_secs(5),
            &never,
        );
        let plan = fixture
            .firewall
            .preview(request, FirewallChange::apply(rule()))
            .unwrap();
        assert!(!plan.is_expired(fixture.clock.system_time()));
        fixture.clock.advance(FIREWALL_PLAN_TTL);
        assert!(plan.is_expired(fixture.clock.system_time()));
    }

}
