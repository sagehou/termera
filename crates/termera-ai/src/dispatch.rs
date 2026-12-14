// SPDX-License-Identifier: GPL-3.0-only

//! Shared tool dispatch: schema, scope, risk, approval, execution and audit.
//!
//! The agent and the MCP server both use this path, so a tool call can never
//! reach an executor without passing the same checks.

use std::{sync::Arc, time::Duration};

use termera_domain::{Error, Owner};

use crate::{
    audit::{AuditCategory, AuditLog},
    bounded::{bounded_text, single_line},
    context::{ConversationId, ToolCall},
    redact::redact_text,
    runtime::CallScope,
    tools::{
        ApprovalDecision, ApprovalPolicy, ApprovalRequest, Approvals, Approver, DEFAULT_PLAN_TTL,
        PolicyDecision, RiskClass, ScopeGrant, ToolDefinition, ToolExecution, ToolOutcome,
        ToolPlan, ToolRegistry, ToolTarget, validate,
    },
};

/// Default longest tool result kept for the model.
pub const MAX_TOOL_OUTPUT_CHARS: usize = 16_384;
/// Longest operator denial reason kept in a tool result.
pub const MAX_DENIAL_CHARS: usize = 160;
/// How often a running tool re-checks cancellation.
const CANCEL_POLL_INTERVAL: Duration = Duration::from_millis(100);

/// Limits applied to one dispatched call.
#[derive(Clone, Copy, Debug)]
pub struct DispatchLimits {
    max_output_chars: usize,
    plan_ttl: Duration,
}

impl DispatchLimits {
    pub const fn new() -> Self {
        Self {
            max_output_chars: MAX_TOOL_OUTPUT_CHARS,
            plan_ttl: DEFAULT_PLAN_TTL,
        }
    }

    pub const fn with_max_output_chars(mut self, chars: usize) -> Self {
        self.max_output_chars = chars;
        self
    }

    pub const fn with_plan_ttl(mut self, ttl: Duration) -> Self {
        self.plan_ttl = ttl;
        self
    }

    pub const fn max_output_chars(self) -> usize {
        self.max_output_chars
    }

    pub const fn plan_ttl(self) -> Duration {
        self.plan_ttl
    }
}

impl Default for DispatchLimits {
    fn default() -> Self {
        Self::new()
    }
}

/// A completed call, without its payload.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct ToolReport {
    name: String,
    target: String,
    risk: RiskClass,
    approved: bool,
    is_error: bool,
    redacted: bool,
}

impl ToolReport {
    pub fn name(&self) -> &str {
        &self.name
    }

    pub fn target(&self) -> &str {
        &self.target
    }

    pub const fn risk(&self) -> RiskClass {
        self.risk
    }

    /// Whether an operator consent was consumed for this call.
    pub const fn approved(&self) -> bool {
        self.approved
    }

    pub const fn is_error(&self) -> bool {
        self.is_error
    }

    /// Whether a credential was removed from the result.
    pub const fn redacted(&self) -> bool {
        self.redacted
    }
}

/// Progress notifications for a client.
pub trait ToolSink: Send {
    fn proposed(&mut self, _plan: &ToolPlan) {}

    fn started(&mut self, _definition: &ToolDefinition, _target: &ToolTarget) {}

    fn finished(&mut self, _report: &ToolReport) {}
}

/// A sink that discards events.
pub struct NoopToolSink;

impl ToolSink for NoopToolSink {}

/// The services a dispatcher needs.
pub struct DispatcherConfig {
    pub owner: Owner,
    pub conversation: Option<ConversationId>,
    pub registry: Arc<ToolRegistry>,
    pub policy: ApprovalPolicy,
    pub grants: ScopeGrant,
    pub approvals: Arc<Approvals>,
    pub audit: Arc<AuditLog>,
    pub limits: DispatchLimits,
}

/// One owner-scoped tool dispatcher.
pub struct Dispatcher {
    owner: Owner,
    conversation: Option<ConversationId>,
    registry: Arc<ToolRegistry>,
    policy: ApprovalPolicy,
    grants: ScopeGrant,
    approvals: Arc<Approvals>,
    audit: Arc<AuditLog>,
    limits: DispatchLimits,
}

impl Dispatcher {
    pub fn new(config: DispatcherConfig) -> Result<Self, Error> {
        if config.grants.owner() != config.owner {
            return Err(Error::PermissionDenied);
        }
        Ok(Self {
            owner: config.owner,
            conversation: config.conversation,
            registry: config.registry,
            policy: config.policy,
            grants: config.grants,
            approvals: config.approvals,
            audit: config.audit,
            limits: config.limits,
        })
    }

    pub const fn owner(&self) -> Owner {
        self.owner
    }

    pub fn policy(&self) -> &ApprovalPolicy {
        &self.policy
    }

    pub fn grants(&self) -> &ScopeGrant {
        &self.grants
    }

    /// Run one call. A policy denial, an invalid call or a failed executor is
    /// returned as an error outcome the model can read; cancellation and an
    /// exhausted deadline abort the run.
    pub async fn dispatch(
        &self,
        call: &ToolCall,
        scope: &CallScope,
        approver: &dyn Approver,
        sink: &mut dyn ToolSink,
    ) -> Result<ToolOutcome, Error> {
        scope.check()?;
        if scope.owner() != self.owner {
            return Err(Error::PermissionDenied);
        }
        let Some((definition, _executor)) = self.registry.find(call.name()) else {
            self.audit.record(
                self.owner,
                AuditCategory::Tool,
                "tool.unknown",
                "rejected",
                Some(call.name()),
            );
            return Ok(ToolOutcome::error("unknown tool"));
        };
        if self.grants.permits_tool(definition.name()).is_err() {
            self.audit.record(
                self.owner,
                AuditCategory::Tool,
                "tool.scope",
                "denied",
                Some(definition.name()),
            );
            return Ok(ToolOutcome::error("tool is not granted to this agent"));
        }
        if let Err(issue) = validate(definition.schema(), call.arguments()) {
            let detail = format!("{} {}", issue.path(), issue.reason());
            self.audit.record(
                self.owner,
                AuditCategory::Tool,
                "tool.invalid",
                "rejected",
                Some(&detail),
            );
            return Ok(ToolOutcome::error(format!("invalid arguments: {detail}")));
        }
        let target = match definition.target_for(call.arguments()) {
            Ok(target) => target,
            Err(error) => {
                self.audit.record(
                    self.owner,
                    AuditCategory::Tool,
                    "tool.target",
                    "rejected",
                    Some(definition.name()),
                );
                return Ok(ToolOutcome::error(format!(
                    "invalid target: {}",
                    error.code()
                )));
            }
        };
        if self.grants.permits(&target).is_err() {
            self.audit.record(
                self.owner,
                AuditCategory::Tool,
                "tool.scope",
                "denied",
                Some(definition.name()),
            );
            return Ok(ToolOutcome::error(
                "target is outside the granted session or workspace scope",
            ));
        }
        let assessment = match definition.assess(call.arguments()) {
            Ok(assessment) => assessment,
            Err(error) => {
                self.audit.record(
                    self.owner,
                    AuditCategory::Tool,
                    "tool.classify",
                    "rejected",
                    Some(definition.name()),
                );
                return Ok(ToolOutcome::error(format!(
                    "invalid arguments: {}",
                    error.code()
                )));
            }
        };
        let mut approved = false;
        match self.policy.decide(assessment.risk(), definition.name()) {
            PolicyDecision::Deny(reason) => {
                self.audit.record(
                    self.owner,
                    AuditCategory::Tool,
                    "tool.denied",
                    "denied",
                    Some(reason),
                );
                return Ok(ToolOutcome::error(format!("denied by policy: {reason}")));
            }
            PolicyDecision::Allow => {}
            PolicyDecision::RequireConsent => {
                let plan = ToolPlan::new(
                    self.owner,
                    self.conversation,
                    definition.name(),
                    target.clone(),
                    assessment.risk(),
                    self.limits.plan_ttl(),
                )?
                .with_preview(definition.description(), call.arguments());
                let plan = self.approvals.propose(plan)?;
                sink.proposed(&plan);
                let request = ApprovalRequest::new(plan.clone());
                let decision = tokio::select! {
                    biased;
                    error = scope.interrupted() => Err(error),
                    result = approver.decide(&request) => result,
                };
                match decision {
                    Err(error) => {
                        self.approvals.deny(self.owner, plan.id())?;
                        return Err(error);
                    }
                    Ok(ApprovalDecision::Approve) => {
                        let consent = self.approvals.approve(self.owner, plan.id())?;
                        self.approvals.consume(&consent)?;
                        approved = true;
                        self.audit.record(
                            self.owner,
                            AuditCategory::Approval,
                            "approval.granted",
                            "approved",
                            Some(&plan.to_string()),
                        );
                    }
                    Ok(ApprovalDecision::Deny { reason }) => {
                        self.approvals.deny(self.owner, plan.id())?;
                        let reason = bounded_text(
                            &single_line(&redact_text(&reason), MAX_DENIAL_CHARS),
                            MAX_DENIAL_CHARS,
                        );
                        self.audit.record(
                            self.owner,
                            AuditCategory::Approval,
                            "approval.denied",
                            "denied",
                            Some(&reason),
                        );
                        return Ok(ToolOutcome::error(format!("operator denied: {reason}")));
                    }
                }
            }
        }
        // An approval may have been pending when the caller cancelled.
        scope.check()?;
        sink.started(&definition, &target);
        let execution = ToolExecution::new(scope, &self.grants, &target, call, &definition);
        let mut running = Box::pin(self.registry.execute(&execution));
        let mut tick = tokio::time::interval(CANCEL_POLL_INTERVAL);
        let mut timeout = Box::pin(tokio::time::sleep_until(tokio::time::Instant::from_std(
            scope.deadline(),
        )));
        let outcome = loop {
            tokio::select! {
                result = &mut running => break result,
                _ = tick.tick() => scope.check()?,
                _ = &mut timeout => return Err(Error::DeadlineExceeded),
            }
        };
        let outcome = match outcome {
            Ok(outcome) => outcome,
            Err(error @ (Error::Cancelled | Error::DeadlineExceeded)) => return Err(error),
            Err(error) => ToolOutcome::error(format!("tool failed: {}", error.code())),
        };
        let redacted_text = redact_text(outcome.text());
        let was_redacted = redacted_text != outcome.text();
        let text = bounded_text(&redacted_text, self.limits.max_output_chars());
        let result = if outcome.is_error() {
            ToolOutcome::error(text)
        } else {
            ToolOutcome::success(text)
        };
        let detail = format!(
            "{} {} {}",
            definition.name(),
            target.code(),
            assessment.risk().code()
        );
        self.audit.record(
            self.owner,
            AuditCategory::Tool,
            "tool.call",
            if result.is_error() { "error" } else { "ok" },
            Some(&detail),
        );
        sink.finished(&ToolReport {
            name: definition.name().to_owned(),
            target: target.display(),
            risk: assessment.risk(),
            approved,
            is_error: result.is_error(),
            redacted: was_redacted,
        });
        Ok(result)
    }
}
