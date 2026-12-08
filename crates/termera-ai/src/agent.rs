// SPDX-License-Identifier: GPL-3.0-only

//! The bounded agent loop.
//!
//! One run streams a model turn, appends the assistant message, dispatches every
//! proposed tool call through the shared policy and scope checks, appends the
//! tool results as untrusted data, and repeats until the model answers, a budget
//! is exhausted, or the caller cancels.

use std::sync::Arc;

use termera_domain::{Error, Owner};

use crate::{
    audit::{AuditCategory, AuditLog},
    context::{Conversation, ConversationId, MAX_MESSAGE_CHARS, MAX_SYSTEM_CHARS, ToolCall},
    dispatch::{DispatchLimits, Dispatcher, DispatcherConfig, ToolReport, ToolSink},
    provider::{ChatEvent, FinishReason, Provider, TokenUsage},
    redact::contains_secret,
    runtime::CallScope,
    skills::Skill,
    tools::{
        ApprovalMode, ApprovalPolicy, Approvals, Approver, RiskClass, ScopeGrant, ToolDefinition,
        ToolPlan, ToolRegistry, ToolTarget,
    },
};

/// Default model turns per run.
pub const DEFAULT_MAX_STEPS: u8 = 8;
/// Largest configured model-turn budget.
pub const MAX_STEPS_LIMIT: u8 = 32;
/// Default tool calls per run.
pub const DEFAULT_MAX_TOOL_CALLS: u16 = 16;
/// Largest configured tool-call budget.
pub const MAX_TOOL_CALLS_LIMIT: u16 = 128;
/// Default tool calls per model turn.
pub const DEFAULT_TOOL_CALLS_PER_STEP: u8 = 4;
/// Largest configured per-turn tool-call budget.
pub const MAX_TOOL_CALLS_PER_STEP_LIMIT: u8 = 16;

/// Budgets for one agent run.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct AgentLimits {
    max_steps: u8,
    max_tool_calls: u16,
    max_tool_calls_per_step: u8,
    max_tool_output_chars: usize,
}

impl AgentLimits {
    pub const fn new() -> Self {
        Self {
            max_steps: DEFAULT_MAX_STEPS,
            max_tool_calls: DEFAULT_MAX_TOOL_CALLS,
            max_tool_calls_per_step: DEFAULT_TOOL_CALLS_PER_STEP,
            max_tool_output_chars: crate::dispatch::MAX_TOOL_OUTPUT_CHARS,
        }
    }

    pub fn with_max_steps(mut self, steps: u8) -> Result<Self, Error> {
        if steps == 0 || steps > MAX_STEPS_LIMIT {
            return Err(Error::InvalidInput);
        }
        self.max_steps = steps;
        Ok(self)
    }

    pub fn with_max_tool_calls(mut self, calls: u16) -> Result<Self, Error> {
        if calls == 0 || calls > MAX_TOOL_CALLS_LIMIT {
            return Err(Error::InvalidInput);
        }
        self.max_tool_calls = calls;
        Ok(self)
    }

    pub fn with_max_tool_calls_per_step(mut self, calls: u8) -> Result<Self, Error> {
        if calls == 0 || calls > MAX_TOOL_CALLS_PER_STEP_LIMIT {
            return Err(Error::InvalidInput);
        }
        self.max_tool_calls_per_step = calls;
        Ok(self)
    }

    pub fn with_max_tool_output_chars(mut self, chars: usize) -> Result<Self, Error> {
        if chars == 0 || chars > crate::dispatch::MAX_TOOL_OUTPUT_CHARS {
            return Err(Error::InvalidInput);
        }
        self.max_tool_output_chars = chars;
        Ok(self)
    }

    pub const fn max_steps(self) -> u8 {
        self.max_steps
    }

    pub const fn max_tool_calls(self) -> u16 {
        self.max_tool_calls
    }

    pub const fn max_tool_calls_per_step(self) -> u8 {
        self.max_tool_calls_per_step
    }

    pub const fn max_tool_output_chars(self) -> usize {
        self.max_tool_output_chars
    }
}

impl Default for AgentLimits {
    fn default() -> Self {
        Self::new()
    }
}

/// The services an agent uses.
pub struct AgentServices {
    pub tools: Arc<ToolRegistry>,
    pub policy: ApprovalPolicy,
    pub grants: ScopeGrant,
    pub approvals: Arc<Approvals>,
    pub audit: Arc<AuditLog>,
    pub limits: AgentLimits,
    pub dispatch: DispatchLimits,
    pub skill: Option<Skill>,
}

/// Events a client renders while a run proceeds.
#[derive(Clone, Debug)]
pub enum AgentEvent {
    Started {
        provider: String,
        model: String,
        conversation: ConversationId,
    },
    TextDelta(String),
    Usage(TokenUsage),
    ToolProposed(ToolPlan),
    ToolStarted {
        name: String,
        target: String,
    },
    ToolFinished(ToolReport),
    Completed {
        text: String,
        usage: TokenUsage,
        steps: u8,
    },
}

/// Receives agent progress on the caller's thread.
pub trait AgentSink: Send {
    fn event(&mut self, event: &AgentEvent);
}

/// A sink that discards events.
pub struct NoopSink;

impl AgentSink for NoopSink {
    fn event(&mut self, _event: &AgentEvent) {}
}

/// The result of one completed run.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct AgentRun {
    text: String,
    usage: TokenUsage,
    steps: u8,
    tool_calls: u16,
    finish: FinishReason,
}

impl AgentRun {
    pub fn text(&self) -> &str {
        &self.text
    }

    pub const fn usage(&self) -> TokenUsage {
        self.usage
    }

    pub const fn steps(&self) -> u8 {
        self.steps
    }

    pub const fn tool_calls(&self) -> u16 {
        self.tool_calls
    }

    pub const fn finish(&self) -> FinishReason {
        self.finish
    }
}

/// One configured agent.
pub struct Agent {
    owner: Owner,
    provider: Provider,
    services: AgentServices,
}

impl Agent {
    pub fn new(owner: Owner, provider: Provider, services: AgentServices) -> Result<Self, Error> {
        if services.grants.owner() != owner {
            return Err(Error::PermissionDenied);
        }
        if services.limits.max_steps() == 0
            || services.limits.max_tool_calls() == 0
            || services.limits.max_tool_calls_per_step() == 0
        {
            return Err(Error::InvalidInput);
        }
        if let Some(skill) = &services.skill {
            if contains_secret(skill.name()) || contains_secret(skill.instructions()) {
                return Err(Error::PermissionDenied);
            }
            for tool in skill.allowed_tools() {
                if services.tools.definition(tool.as_str()).is_none() {
                    return Err(Error::InvalidInput);
                }
                services.grants.permits_tool(tool.as_str())?;
            }
        }
        Ok(Self {
            owner,
            provider,
            services,
        })
    }

    pub const fn owner(&self) -> Owner {
        self.owner
    }

    pub fn profile(&self) -> crate::provider::ProviderProfile {
        self.provider.profile().clone()
    }

    /// Run until the model answers, a budget is exhausted, or the caller stops.
    pub async fn run(
        &self,
        conversation: &mut Conversation,
        scope: &CallScope,
        approver: &dyn Approver,
        sink: &mut dyn AgentSink,
    ) -> Result<AgentRun, Error> {
        if conversation.owner() != self.owner || scope.owner() != self.owner {
            return Err(Error::PermissionDenied);
        }
        let profile = self.provider.profile();
        self.services.audit.record(
            self.owner,
            AuditCategory::Provider,
            "agent.start",
            "started",
            Some(&format!(
                "{} {} conversation={}",
                profile.name(),
                profile.model(),
                conversation.id()
            )),
        );
        sink.event(&AgentEvent::Started {
            provider: profile.name().to_owned(),
            model: profile.model().to_owned(),
            conversation: conversation.id(),
        });
        let dispatcher = Dispatcher::new(DispatcherConfig {
            owner: self.owner,
            conversation: Some(conversation.id()),
            registry: self.services.tools.clone(),
            policy: self.services.policy.clone(),
            grants: self.services.grants.clone(),
            approvals: self.services.approvals.clone(),
            audit: self.services.audit.clone(),
            limits: self
                .services
                .dispatch
                .with_max_output_chars(self.services.limits.max_tool_output_chars()),
        })?;
        let tools = self.allowed_tools();
        let mut usage = TokenUsage::default();
        let mut total_calls = 0_u16;
        for step in 1..=self.services.limits.max_steps() {
            scope.check()?;
            let request = self.request_conversation(conversation)?;
            let mut stream = self.provider.open(&request, &tools, scope).await?;
            let mut text = String::new();
            let mut text_chars = 0_usize;
            let mut calls: Vec<ToolCall> = Vec::new();
            let mut finish = FinishReason::Unknown;
            while let Some(event) = stream.next(scope).await? {
                match event {
                    ChatEvent::Text(delta) => {
                        text_chars = text_chars.saturating_add(delta.chars().count());
                        if text_chars > MAX_MESSAGE_CHARS {
                            return Err(Error::ResourceExhausted);
                        }
                        text.push_str(&delta);
                        sink.event(&AgentEvent::TextDelta(delta));
                    }
                    ChatEvent::ToolCall(call) => {
                        if calls.len() >= self.services.limits.max_tool_calls_per_step() as usize {
                            return Err(Error::ResourceExhausted);
                        }
                        calls.push(call);
                    }
                    ChatEvent::Usage(value) => {
                        usage = value;
                        sink.event(&AgentEvent::Usage(value));
                    }
                    ChatEvent::Finish(reason) => finish = reason,
                }
            }
            if text.is_empty() && calls.is_empty() {
                return Err(Error::Unavailable);
            }
            self.services.audit.record(
                self.owner,
                AuditCategory::Provider,
                "provider.turn",
                "ok",
                Some(&format!(
                    "{} step={} tools={} usage={}",
                    profile.model(),
                    step,
                    calls.len(),
                    usage.total()
                )),
            );
            conversation.push_assistant(&text, calls.clone())?;
            if calls.is_empty() {
                self.services.audit.record(
                    self.owner,
                    AuditCategory::Provider,
                    "agent.completed",
                    "ok",
                    Some(&format!("steps={step} tool_calls={total_calls}")),
                );
                sink.event(&AgentEvent::Completed {
                    text: text.clone(),
                    usage,
                    steps: step,
                });
                return Ok(AgentRun {
                    text,
                    usage,
                    steps: step,
                    tool_calls: total_calls,
                    finish,
                });
            }
            for call in calls {
                scope.check()?;
                if total_calls >= self.services.limits.max_tool_calls() {
                    self.services.audit.record(
                        self.owner,
                        AuditCategory::Provider,
                        "agent.budget",
                        "exhausted",
                        Some("tool_calls"),
                    );
                    return Err(Error::ResourceExhausted);
                }
                total_calls += 1;
                let mut tool_sink = AgentToolSink { sink: &mut *sink };
                let outcome = dispatcher
                    .dispatch(&call, scope, approver, &mut tool_sink)
                    .await?;
                conversation.push_tool(
                    call.id(),
                    call.name(),
                    outcome.text(),
                    outcome.is_error(),
                )?;
            }
        }
        self.services.audit.record(
            self.owner,
            AuditCategory::Provider,
            "agent.budget",
            "exhausted",
            Some("steps"),
        );
        Err(Error::ResourceExhausted)
    }

    fn allowed_tools(&self) -> Vec<ToolDefinition> {
        self.services
            .tools
            .definitions()
            .into_iter()
            .filter(|definition| {
                self.services.grants.permits_tool(definition.name()).is_ok()
                    && self
                        .services
                        .skill
                        .as_ref()
                        .is_none_or(|skill| skill.allows(definition.name()))
                    && (self.services.policy.mode() != ApprovalMode::ReadOnly
                        || definition.risk() == RiskClass::ReadOnly)
            })
            .collect()
    }

    fn request_conversation(&self, conversation: &Conversation) -> Result<Conversation, Error> {
        let mut request = conversation.clone();
        let Some(skill) = &self.services.skill else {
            return Ok(request);
        };
        if contains_secret(skill.name()) || contains_secret(skill.instructions()) {
            return Err(Error::PermissionDenied);
        }
        let mut system = conversation.system().map(str::to_owned).unwrap_or_default();
        if !system.is_empty() {
            system.push_str("\n\n");
        }
        system.push_str("Skill: ");
        system.push_str(skill.name());
        system.push('\n');
        system.push_str(skill.instructions());
        if system.chars().count() > MAX_SYSTEM_CHARS {
            return Err(Error::InvalidInput);
        }
        request.set_system(&system)?;
        Ok(request)
    }
}

struct AgentToolSink<'a> {
    sink: &'a mut dyn AgentSink,
}

impl ToolSink for AgentToolSink<'_> {
    fn proposed(&mut self, plan: &ToolPlan) {
        self.sink.event(&AgentEvent::ToolProposed(plan.clone()));
    }

    fn started(&mut self, definition: &ToolDefinition, target: &ToolTarget) {
        self.sink.event(&AgentEvent::ToolStarted {
            name: definition.name().to_owned(),
            target: target.display(),
        });
    }

    fn finished(&mut self, report: &ToolReport) {
        self.sink.event(&AgentEvent::ToolFinished(report.clone()));
    }
}
