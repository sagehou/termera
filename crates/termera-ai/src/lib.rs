// SPDX-License-Identifier: GPL-3.0-only

//! UI-independent AI services for P20 [#16](https://github.com/sagehou/termera/issues/16).
//!
//! The crate provides:
//!
//! - OpenAI-compatible and Anthropic-compatible providers with bounded context,
//!   streamed responses, deadlines and cancellation.
//! - A tool contract with JSON Schema validation, command and SQL risk
//!   classification, a workspace and session scope, and approval modes with
//!   single-use consent.
//! - A bounded agent loop that sends tool results back as untrusted data and
//!   never places a credential in a model context.
//! - Owner-scoped Skills and a prompt library.
//! - An MCP client and server over framed JSON-RPC with authentication,
//!   permissions, bounded results and cancellation.
//!
//! The crate uses Rust's standard library, Tokio, reqwest with rustls and
//! `serde_json`. It does not depend on a UI framework or a terminal engine.

#![forbid(unsafe_code)]

mod agent;
mod audit;
mod bounded;
mod context;
mod dispatch;
pub mod mcp;
pub mod provider;
mod redact;
mod runtime;
mod secret;
mod skills;
mod sync;
pub mod tools;

pub use agent::{
    Agent, AgentEvent, AgentLimits, AgentRun, AgentServices, AgentSink, DEFAULT_MAX_STEPS,
    DEFAULT_MAX_TOOL_CALLS, DEFAULT_TOOL_CALLS_PER_STEP, MAX_STEPS_LIMIT, MAX_TOOL_CALLS_LIMIT,
    MAX_TOOL_CALLS_PER_STEP_LIMIT, NoopSink,
};
pub use audit::{AuditCategory, AuditEntry, AuditLog, MAX_AUDIT_ENTRIES, MAX_AUDIT_OWNERS};
pub use bounded::{
    BoundedSet, MAX_DETAIL_CHARS, MAX_ENTRY_CHARS, bounded_bytes, bounded_text, single_line,
};
pub use context::{
    ContextId, ContextItem, ContextKind, ContextPolicy, ContextWarning, Conversation,
    ConversationId, MAX_CONTEXT_CHARS, MAX_CONTEXT_ITEM_CHARS, MAX_CONTEXT_ITEMS,
    MAX_MESSAGE_CHARS, MAX_MESSAGES, MAX_SYSTEM_CHARS, MAX_TOOL_ARGUMENT_BYTES,
    MAX_TOOL_CALLS_PER_MESSAGE, MAX_WARNINGS, Message, Role, ToolCall, UNTRUSTED_END,
    UNTRUSTED_NOTICE, injection_signals, tool_output_block,
};
pub use dispatch::{
    DispatchLimits, Dispatcher, DispatcherConfig, MAX_DENIAL_CHARS, MAX_TOOL_OUTPUT_CHARS,
    NoopToolSink, ToolReport, ToolSink,
};
pub use redact::{SecretKind, contains_secret, detect_secrets, redact_json, redact_text};
pub use runtime::{CallScope, Cancellation};
pub use secret::{MAX_SECRET_BYTES, SecretText};
pub use skills::{
    MAX_PROMPT_BODY_CHARS, MAX_PROMPT_VALUE_CHARS, MAX_PROMPT_VARIABLES, MAX_PROMPTS_PER_OWNER,
    MAX_RENDERED_PROMPT_CHARS, MAX_SKILL_DESCRIPTION_CHARS, MAX_SKILL_INSTRUCTIONS_CHARS,
    MAX_SKILL_NAME_CHARS, MAX_SKILL_TOOLS, MAX_SKILLS_PER_OWNER, PromptId, PromptLibrary,
    PromptTemplate, Skill, SkillId, SkillRegistry, prompt_secret_kinds, prompt_variables,
};
