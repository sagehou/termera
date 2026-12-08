// SPDX-License-Identifier: GPL-3.0-only

//! Approval modes, confirmation plans and single-use consent.
//!
//! A plan is a bounded, redacted preview of one tool call. The policy decides
//! whether the call may run immediately, needs the operator's consent, or is
//! denied. Consent is bound to the plan digest, the owner, and an expiry, and it
//! is consumed exactly once.

use std::{
    collections::VecDeque,
    fmt,
    sync::Mutex,
    time::{Duration, Instant},
};

use serde_json::Value;
use termera_domain::{CapabilityFuture, Error, Owner};

use crate::{
    bounded::{MAX_DETAIL_CHARS, bounded_text, single_line},
    context::ConversationId,
    redact::redact_json,
    sync::lock,
    tools::{RiskClass, ToolTarget, valid_tool_name},
};

/// Most plans waiting for a decision.
pub const MAX_PENDING_PLANS: usize = 16;
/// Default time an operator has to decide.
pub const DEFAULT_PLAN_TTL: Duration = Duration::from_secs(300);
/// Longest preview shown for one plan.
pub const MAX_PLAN_PREVIEW_CHARS: usize = 480;
/// Most consumed consents remembered for replay rejection.
pub const MAX_USED_CONSENTS: usize = 256;
/// Most tools trusted to mutate without a per-call prompt.
pub const MAX_TRUSTED_TOOLS: usize = 16;

/// How much the operator wants to be asked.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum ApprovalMode {
    /// Refuse every mutation; only read-only tools run.
    ReadOnly,
    /// Ask before every mutation.
    Ask,
    /// Run mutations without asking, but never a destructive one.
    Trusted,
}

impl ApprovalMode {
    pub const fn code(self) -> &'static str {
        match self {
            Self::ReadOnly => "read_only",
            Self::Ask => "ask",
            Self::Trusted => "trusted",
        }
    }
}

/// The decision for one tool call before it reaches an executor.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum PolicyDecision {
    Allow,
    RequireConsent,
    Deny(&'static str),
}

impl PolicyDecision {
    pub const fn code(self) -> &'static str {
        match self {
            Self::Allow => "allow",
            Self::RequireConsent => "consent",
            Self::Deny(reason) => reason,
        }
    }
}

/// A configurable approval policy.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct ApprovalPolicy {
    mode: ApprovalMode,
    allow_destructive: bool,
    max_risk: RiskClass,
    trusted_tools: Vec<String>,
}

impl ApprovalPolicy {
    pub const fn new(mode: ApprovalMode) -> Self {
        Self {
            mode,
            allow_destructive: false,
            max_risk: RiskClass::Destructive,
            trusted_tools: Vec::new(),
        }
    }

    pub const fn read_only() -> Self {
        Self::new(ApprovalMode::ReadOnly)
    }

    pub const fn ask() -> Self {
        Self::new(ApprovalMode::Ask)
    }

    pub const fn trusted() -> Self {
        Self::new(ApprovalMode::Trusted)
    }

    /// Allow a destructive operation to be proposed for confirmation. It is
    /// always confirmed, even in trusted mode.
    pub const fn with_destructive(mut self, allow: bool) -> Self {
        self.allow_destructive = allow;
        self
    }

    pub const fn with_max_risk(mut self, risk: RiskClass) -> Self {
        self.max_risk = risk;
        self
    }

    /// Trust one tool to mutate without a per-call prompt in trusted mode.
    /// Destructive operations still require consent.
    pub fn with_trusted_tool(mut self, tool: &str) -> Result<Self, Error> {
        if !valid_tool_name(tool) {
            return Err(Error::InvalidInput);
        }
        if !self.trusted_tools.iter().any(|existing| existing == tool) {
            if self.trusted_tools.len() >= MAX_TRUSTED_TOOLS {
                return Err(Error::ResourceExhausted);
            }
            self.trusted_tools.push(tool.to_owned());
        }
        Ok(self)
    }

    pub const fn mode(&self) -> ApprovalMode {
        self.mode
    }

    pub const fn allows_destructive(&self) -> bool {
        self.allow_destructive
    }

    pub const fn max_risk(&self) -> RiskClass {
        self.max_risk
    }

    pub fn trusted_tools(&self) -> &[String] {
        &self.trusted_tools
    }

    pub fn decide(&self, risk: RiskClass, tool: &str) -> PolicyDecision {
        if risk > self.max_risk {
            return PolicyDecision::Deny("risk_above_limit");
        }
        if risk == RiskClass::ReadOnly {
            return PolicyDecision::Allow;
        }
        if risk == RiskClass::Destructive && !self.allow_destructive {
            return PolicyDecision::Deny("destructive_disabled");
        }
        match self.mode {
            ApprovalMode::ReadOnly => PolicyDecision::Deny("read_only_mode"),
            ApprovalMode::Ask => PolicyDecision::RequireConsent,
            ApprovalMode::Trusted => {
                // Trusted mode does not blanket-allow mutations: only a tool
                // the operator listed explicitly runs without a prompt.
                if risk == RiskClass::Mutating
                    && self.trusted_tools.iter().any(|trusted| trusted == tool)
                {
                    PolicyDecision::Allow
                } else {
                    PolicyDecision::RequireConsent
                }
            }
        }
    }
}

impl Default for ApprovalPolicy {
    fn default() -> Self {
        Self::ask()
    }
}

/// A bounded, redacted preview of one tool call.
#[derive(Clone, Debug)]
pub struct ToolPlan {
    id: u64,
    owner: Owner,
    conversation: Option<ConversationId>,
    tool: String,
    target: ToolTarget,
    risk: RiskClass,
    preview: String,
    digest: u64,
    expires_at: Instant,
}

impl ToolPlan {
    /// Start a plan. The preview and digest are filled in by
    /// [`ToolPlan::with_preview`] once the arguments are known.
    pub fn new(
        owner: Owner,
        conversation: Option<ConversationId>,
        tool: &str,
        target: ToolTarget,
        risk: RiskClass,
        ttl: Duration,
    ) -> Result<Self, Error> {
        if !valid_tool_name(tool) {
            return Err(Error::InvalidInput);
        }
        Ok(Self {
            id: 0,
            owner,
            conversation,
            tool: tool.to_owned(),
            target,
            risk,
            preview: String::new(),
            digest: 0,
            expires_at: Instant::now() + ttl.max(Duration::from_millis(1)),
        })
    }

    /// Bind the effect description and arguments to the plan. The preview is
    /// redacted and the digest is what a consent is checked against.
    pub fn with_preview(mut self, effect: &str, arguments: &Value) -> Self {
        self.preview = plan_preview(effect, arguments);
        self.digest = digest_of(&self.tool, &self.target, arguments);
        self
    }

    pub const fn id(&self) -> u64 {
        self.id
    }

    pub const fn owner(&self) -> Owner {
        self.owner
    }

    pub const fn conversation(&self) -> Option<ConversationId> {
        self.conversation
    }

    pub fn tool(&self) -> &str {
        &self.tool
    }

    pub fn target(&self) -> &ToolTarget {
        &self.target
    }

    pub const fn risk(&self) -> RiskClass {
        self.risk
    }

    pub fn preview(&self) -> &str {
        &self.preview
    }

    pub const fn digest(&self) -> u64 {
        self.digest
    }

    pub const fn expires_at(&self) -> Instant {
        self.expires_at
    }
}

/// A single-use approval for one plan.
#[derive(Clone, Debug)]
pub struct Consent {
    plan: u64,
    owner: Owner,
    digest: u64,
    granted_at: Instant,
    expires_at: Instant,
}

impl Consent {
    pub const fn plan(&self) -> u64 {
        self.plan
    }

    pub const fn owner(&self) -> Owner {
        self.owner
    }

    pub const fn digest(&self) -> u64 {
        self.digest
    }

    pub const fn granted_at(&self) -> Instant {
        self.granted_at
    }

    pub const fn expires_at(&self) -> Instant {
        self.expires_at
    }
}

/// The question an approver answers.
#[derive(Clone, Debug)]
pub struct ApprovalRequest {
    plan: ToolPlan,
}

impl ApprovalRequest {
    pub const fn new(plan: ToolPlan) -> Self {
        Self { plan }
    }

    pub const fn plan(&self) -> &ToolPlan {
        &self.plan
    }
}

/// The operator's answer.
#[derive(Clone, Debug, Eq, PartialEq)]
pub enum ApprovalDecision {
    Approve,
    Deny { reason: String },
}

impl ApprovalDecision {
    pub fn deny(reason: impl Into<String>) -> Self {
        Self::Deny {
            reason: reason.into(),
        }
    }

    pub const fn is_approved(&self) -> bool {
        matches!(self, Self::Approve)
    }
}

/// An asynchronous operator decision, typically a client dialog.
pub trait Approver: Send + Sync {
    fn decide<'a>(&'a self, request: &'a ApprovalRequest)
    -> CapabilityFuture<'a, ApprovalDecision>;
}

/// An approver that always gives the same answer. It exists for tests and for
/// a trusted local profile.
pub struct AutoApprover {
    approve: bool,
}

impl AutoApprover {
    pub const fn approve() -> Self {
        Self { approve: true }
    }

    pub const fn deny() -> Self {
        Self { approve: false }
    }
}

impl Approver for AutoApprover {
    fn decide<'a>(
        &'a self,
        _request: &'a ApprovalRequest,
    ) -> CapabilityFuture<'a, ApprovalDecision> {
        Box::pin(async move {
            if self.approve {
                Ok(ApprovalDecision::Approve)
            } else {
                Ok(ApprovalDecision::deny("operator denied the request"))
            }
        })
    }
}

#[derive(Debug, Default)]
struct ApprovalState {
    next_id: u64,
    pending: VecDeque<ToolPlan>,
    consents: VecDeque<Consent>,
    used: VecDeque<u64>,
}

/// Pending plans and issued consents.
#[derive(Debug, Default)]
pub struct Approvals {
    state: Mutex<ApprovalState>,
}

impl Approvals {
    pub fn new() -> Self {
        Self::default()
    }

    /// Register a plan and assign it an identifier.
    pub fn propose(&self, mut plan: ToolPlan) -> Result<ToolPlan, Error> {
        let mut state = lock(&self.state);
        if state.pending.len() >= MAX_PENDING_PLANS {
            return Err(Error::ResourceExhausted);
        }
        state.next_id = state.next_id.saturating_add(1);
        plan.id = state.next_id;
        state.pending.push_back(plan.clone());
        Ok(plan)
    }

    pub fn pending(&self, owner: Owner) -> Vec<ToolPlan> {
        lock(&self.state)
            .pending
            .iter()
            .filter(|plan| plan.owner == owner)
            .cloned()
            .collect()
    }

    /// Approve a pending plan. The returned consent is bound to the plan.
    pub fn approve(&self, owner: Owner, id: u64) -> Result<Consent, Error> {
        let mut state = lock(&self.state);
        let position = state
            .pending
            .iter()
            .position(|plan| plan.id == id && plan.owner == owner)
            .ok_or(Error::NotFound)?;
        let plan = state.pending.remove(position).ok_or(Error::NotFound)?;
        if Instant::now() >= plan.expires_at {
            return Err(Error::DeadlineExceeded);
        }
        let consent = Consent {
            plan: plan.id,
            owner,
            digest: plan.digest,
            granted_at: Instant::now(),
            expires_at: plan.expires_at,
        };
        state.consents.push_back(consent.clone());
        if state.consents.len() > MAX_PENDING_PLANS {
            state.consents.pop_front();
        }
        Ok(consent)
    }

    /// Withdraw a pending plan without granting consent.
    pub fn deny(&self, owner: Owner, id: u64) -> Result<(), Error> {
        let mut state = lock(&self.state);
        let position = state
            .pending
            .iter()
            .position(|plan| plan.id == id && plan.owner == owner)
            .ok_or(Error::NotFound)?;
        state.pending.remove(position);
        Ok(())
    }

    /// Consume a consent exactly once.
    pub fn consume(&self, consent: &Consent) -> Result<(), Error> {
        let mut state = lock(&self.state);
        if Instant::now() >= consent.expires_at {
            return Err(Error::DeadlineExceeded);
        }
        if state.used.contains(&consent.plan) {
            return Err(Error::Conflict);
        }
        let position = state
            .consents
            .iter()
            .position(|stored| {
                stored.plan == consent.plan
                    && stored.digest == consent.digest
                    && stored.owner == consent.owner
            })
            .ok_or(Error::PermissionDenied)?;
        state.consents.remove(position);
        if state.used.len() >= MAX_USED_CONSENTS {
            state.used.pop_front();
        }
        state.used.push_back(consent.plan);
        Ok(())
    }

    /// Drop expired plans and consents.
    pub fn expire(&self) {
        let now = Instant::now();
        let mut state = lock(&self.state);
        state.pending.retain(|plan| plan.expires_at > now);
        state.consents.retain(|consent| consent.expires_at > now);
    }

    pub fn len(&self) -> usize {
        lock(&self.state).pending.len()
    }

    pub fn is_empty(&self) -> bool {
        self.len() == 0
    }
}

fn plan_preview(effect: &str, arguments: &Value) -> String {
    let effect = single_line(&crate::redact::redact_text(effect), MAX_DETAIL_CHARS);
    let mut redacted = arguments.clone();
    redact_json(&mut redacted);
    let encoded = match serde_json::to_string(&redacted) {
        Ok(encoded) => encoded,
        Err(_) => return bounded_text(&effect, MAX_PLAN_PREVIEW_CHARS),
    };
    let mut preview = String::with_capacity(effect.len() + encoded.len() + 1);
    preview.push_str(&effect);
    preview.push('\n');
    preview.push_str(&encoded);
    bounded_text(&preview, MAX_PLAN_PREVIEW_CHARS)
}

fn digest_of(tool: &str, target: &ToolTarget, arguments: &Value) -> u64 {
    let mut bytes = String::new();
    bytes.push_str(tool);
    bytes.push('\n');
    bytes.push_str(&target.display());
    bytes.push('\n');
    canonical_json(arguments, &mut bytes);
    fnv1a(bytes.as_bytes())
}

fn canonical_json(value: &Value, output: &mut String) {
    match value {
        Value::Object(entries) => {
            output.push('{');
            let mut keys: Vec<&String> = entries.keys().collect();
            keys.sort();
            for (index, key) in keys.iter().enumerate() {
                if index > 0 {
                    output.push(',');
                }
                output.push_str(key);
                output.push(':');
                canonical_json(&entries[*key], output);
            }
            output.push('}');
        }
        Value::Array(items) => {
            output.push('[');
            for (index, item) in items.iter().enumerate() {
                if index > 0 {
                    output.push(',');
                }
                canonical_json(item, output);
            }
            output.push(']');
        }
        _ => output.push_str(&value.to_string()),
    }
}

fn fnv1a(bytes: &[u8]) -> u64 {
    let mut hash = 0xcbf2_9ce4_8422_2325_u64;
    for byte in bytes {
        hash ^= u64::from(*byte);
        hash = hash.wrapping_mul(0x0000_0100_0000_01b3);
    }
    hash
}

impl fmt::Display for ToolPlan {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(
            formatter,
            "{} → {} ({})",
            self.tool,
            self.target.display(),
            self.risk.code()
        )
    }
}

#[cfg(test)]
mod tests {
    use serde_json::json;
    use termera_domain::{TenantId, UserId};

    use super::*;

    fn owner(user: u128) -> Owner {
        Owner {
            tenant_id: TenantId::new(1).unwrap(),
            user_id: UserId::new(user).unwrap(),
        }
    }

    fn conversation() -> ConversationId {
        ConversationId::new(1).unwrap()
    }

    fn plan(owner: Owner) -> ToolPlan {
        ToolPlan::new(
            owner,
            Some(conversation()),
            "ssh.run_command",
            ToolTarget::Session(termera_domain::SessionId::new(1).unwrap()),
            RiskClass::Mutating,
            DEFAULT_PLAN_TTL,
        )
        .unwrap()
        .with_preview(
            "Run a command on the session",
            &json!({"command": "echo hello", "api_key": "hunter2"}),
        )
    }

    #[test]
    fn policies_cover_read_only_trusted_and_destructive_rules() {
        assert_eq!(
            ApprovalPolicy::read_only().decide(RiskClass::Mutating, "terminal.send"),
            PolicyDecision::Deny("read_only_mode")
        );
        assert_eq!(
            ApprovalPolicy::read_only().decide(RiskClass::ReadOnly, "terminal.read"),
            PolicyDecision::Allow
        );
        assert_eq!(
            ApprovalPolicy::ask().decide(RiskClass::Mutating, "terminal.send"),
            PolicyDecision::RequireConsent
        );
        assert_eq!(
            ApprovalPolicy::trusted().decide(RiskClass::Mutating, "terminal.send"),
            PolicyDecision::RequireConsent
        );
        assert_eq!(
            ApprovalPolicy::trusted()
                .with_trusted_tool("terminal.send")
                .unwrap()
                .decide(RiskClass::Mutating, "terminal.send"),
            PolicyDecision::Allow
        );
        assert_eq!(
            ApprovalPolicy::trusted()
                .with_trusted_tool("terminal.send")
                .unwrap()
                .decide(RiskClass::Mutating, "terminal.read"),
            PolicyDecision::RequireConsent
        );
        assert_eq!(
            ApprovalPolicy::trusted().decide(RiskClass::Destructive, "terminal.send"),
            PolicyDecision::Deny("destructive_disabled")
        );
        assert_eq!(
            ApprovalPolicy::trusted()
                .with_destructive(true)
                .decide(RiskClass::Destructive, "terminal.send"),
            PolicyDecision::RequireConsent
        );
        assert_eq!(
            ApprovalPolicy::trusted()
                .with_trusted_tool("ssh.exec")
                .unwrap()
                .with_destructive(true)
                .decide(RiskClass::Destructive, "ssh.exec"),
            PolicyDecision::RequireConsent
        );
        assert_eq!(
            ApprovalPolicy::trusted()
                .with_trusted_tool("ssh.exec")
                .unwrap()
                .decide(RiskClass::Destructive, "ssh.exec"),
            PolicyDecision::Deny("destructive_disabled")
        );
        assert_eq!(
            ApprovalPolicy::trusted()
                .with_max_risk(RiskClass::ReadOnly)
                .decide(RiskClass::Mutating, "terminal.send"),
            PolicyDecision::Deny("risk_above_limit")
        );
        assert!(
            ApprovalPolicy::trusted()
                .with_trusted_tool("Bad Tool")
                .is_err()
        );
    }

    #[test]
    fn plans_redact_credentials_and_digest_stably() {
        let draft = plan(owner(1));
        assert!(!draft.preview().contains("hunter2"));
        assert!(draft.preview().contains("<redacted>"));
        let same = plan(owner(1));
        assert_eq!(draft.digest(), same.digest());
        let different = ToolPlan::new(
            owner(1),
            Some(conversation()),
            "ssh.run_command",
            ToolTarget::Session(termera_domain::SessionId::new(1).unwrap()),
            RiskClass::Mutating,
            DEFAULT_PLAN_TTL,
        )
        .unwrap()
        .with_preview(
            "Run a command on the session",
            &json!({"command": "echo other"}),
        );
        assert_ne!(draft.digest(), different.digest());
    }

    #[test]
    fn consent_is_owner_scoped_and_single_use() {
        let approvals = Approvals::new();
        let plan = approvals.propose(plan(owner(1))).unwrap();
        assert_eq!(plan.id(), 1);
        assert_eq!(approvals.pending(owner(1)).len(), 1);
        assert!(approvals.pending(owner(2)).is_empty());
        assert!(matches!(
            approvals.approve(owner(2), plan.id()),
            Err(Error::NotFound)
        ));

        let consent = approvals.approve(owner(1), plan.id()).unwrap();
        assert!(approvals.pending(owner(1)).is_empty());
        assert_eq!(approvals.consume(&consent), Ok(()));
        assert!(matches!(approvals.consume(&consent), Err(Error::Conflict)));
    }

    #[test]
    fn denial_removes_the_plan_and_expiry_is_enforced() {
        let approvals = Approvals::new();
        let plan = approvals.propose(plan(owner(1))).unwrap();
        assert_eq!(approvals.deny(owner(1), plan.id()), Ok(()));
        assert!(matches!(
            approvals.approve(owner(1), plan.id()),
            Err(Error::NotFound)
        ));

        let stale = ToolPlan::new(
            owner(1),
            Some(conversation()),
            "terminal.send",
            ToolTarget::None,
            RiskClass::Mutating,
            Duration::ZERO,
        )
        .unwrap()
        .with_preview("Send text", &json!({}));
        let stale = approvals.propose(stale).unwrap();
        std::thread::sleep(Duration::from_millis(2));
        assert!(matches!(
            approvals.approve(owner(1), stale.id()),
            Err(Error::DeadlineExceeded)
        ));
    }

    #[test]
    fn pending_plans_are_bounded() {
        let approvals = Approvals::new();
        for _ in 0..MAX_PENDING_PLANS {
            approvals.propose(plan(owner(1))).unwrap();
        }
        assert!(matches!(
            approvals.propose(plan(owner(1))),
            Err(Error::ResourceExhausted)
        ));
        approvals.expire();
        assert_eq!(approvals.len(), MAX_PENDING_PLANS);
    }
}
