// SPDX-License-Identifier: GPL-3.0-only

//! Tool definitions, execution and the built-in operational catalog.
//!
//! A tool definition is the contract a model sees: a name, a description, a
//! validated JSON Schema and a declared risk. The executor that performs the
//! work is supplied by the client that owns the terminal, database, file or host
//! capability, so this crate never performs I/O by itself.

mod policy;
mod risk;
mod schema;
mod scope;

pub use policy::{
    ApprovalDecision, ApprovalMode, ApprovalPolicy, ApprovalRequest, Approvals, Approver,
    AutoApprover, Consent, DEFAULT_PLAN_TTL, MAX_PENDING_PLANS, MAX_PLAN_PREVIEW_CHARS,
    PolicyDecision, ToolPlan,
};
pub use risk::{
    MAX_COMMAND_CHARS, MAX_COMMAND_REASONS, RiskAssessment, RiskClass, classify_command,
    classify_sql,
};
pub use schema::{MAX_SCHEMA_BYTES, SchemaIssue, validate, validate_schema};
pub use scope::{
    MAX_PATH_CHARS, MAX_SCOPE_CONNECTIONS, MAX_SCOPE_SESSIONS, MAX_SCOPE_TOOLS,
    MAX_WORKSPACE_ROOTS, ScopeGrant, ToolExecution, ToolTarget, normalize_path, valid_tool_name,
};

use std::{fmt, sync::Arc, sync::Mutex};

use serde_json::{Value, json};
use termera_domain::{CapabilityFuture, Error};

use crate::{bounded::bounded_text, sync::lock};

/// Longest tool name.
pub const MAX_TOOL_NAME_CHARS: usize = 64;
/// Longest tool description.
pub const MAX_TOOL_DESCRIPTION_CHARS: usize = 512;
/// Most tools one registry holds.
pub const MAX_REGISTERED_TOOLS: usize = 64;

/// A validated tool name.
#[derive(Clone, Debug, Eq, Hash, Ord, PartialEq, PartialOrd)]
pub struct ToolName(String);

impl ToolName {
    pub fn new(text: &str) -> Result<Self, Error> {
        if !valid_tool_name(text) {
            return Err(Error::InvalidInput);
        }
        Ok(Self(text.to_owned()))
    }

    pub fn as_str(&self) -> &str {
        &self.0
    }
}

impl fmt::Display for ToolName {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter.write_str(&self.0)
    }
}

/// The kind of resource a tool addresses. The call's argument names the
/// concrete identifier.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum TargetKind {
    Session,
    Connection,
    Path,
    Host,
    None,
}

impl TargetKind {
    pub const fn code(self) -> &'static str {
        match self {
            Self::Session => "session",
            Self::Connection => "connection",
            Self::Path => "path",
            Self::Host => "host",
            Self::None => "none",
        }
    }
}

/// Whether an argument carries a command or SQL statement whose risk must be
/// classified in addition to the declared tool risk.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum ArgumentRisk {
    None,
    Command,
    Sql,
}

/// A registered tool contract.
#[derive(Clone, Debug, PartialEq)]
pub struct ToolDefinition {
    name: ToolName,
    description: String,
    schema: Value,
    risk: RiskClass,
    target: TargetKind,
    argument_risk: ArgumentRisk,
}

impl ToolDefinition {
    pub fn new(
        name: &str,
        description: &str,
        schema: Value,
        risk: RiskClass,
        target: TargetKind,
    ) -> Result<Self, Error> {
        let name = ToolName::new(name)?;
        let description = bounded_text(description, MAX_TOOL_DESCRIPTION_CHARS);
        if description.trim().is_empty() {
            return Err(Error::InvalidInput);
        }
        validate_schema(&schema)?;
        Ok(Self {
            name,
            description,
            schema,
            risk,
            target,
            argument_risk: ArgumentRisk::None,
        })
    }

    pub const fn with_argument_risk(mut self, risk: ArgumentRisk) -> Self {
        self.argument_risk = risk;
        self
    }

    pub fn name(&self) -> &str {
        self.name.as_str()
    }

    pub fn tool_name(&self) -> &ToolName {
        &self.name
    }

    pub fn description(&self) -> &str {
        &self.description
    }

    pub fn schema(&self) -> &Value {
        &self.schema
    }

    pub const fn risk(&self) -> RiskClass {
        self.risk
    }

    pub const fn target(&self) -> TargetKind {
        self.target
    }

    pub const fn argument_risk(&self) -> ArgumentRisk {
        self.argument_risk
    }

    /// The target of this call, after validating the identifier or path.
    pub fn target_for(&self, arguments: &Value) -> Result<ToolTarget, Error> {
        match self.target {
            TargetKind::Session => {
                let text = arguments
                    .get("session_id")
                    .and_then(Value::as_str)
                    .ok_or(Error::InvalidInput)?;
                Ok(ToolTarget::Session(
                    text.parse().map_err(|_| Error::InvalidInput)?,
                ))
            }
            TargetKind::Connection => {
                let text = arguments
                    .get("connection_id")
                    .and_then(Value::as_str)
                    .ok_or(Error::InvalidInput)?;
                Ok(ToolTarget::Connection(
                    text.parse().map_err(|_| Error::InvalidInput)?,
                ))
            }
            TargetKind::Path => {
                let text = arguments
                    .get("path")
                    .and_then(Value::as_str)
                    .ok_or(Error::InvalidInput)?;
                Ok(ToolTarget::Path(normalize_path(text)?))
            }
            TargetKind::Host => Ok(ToolTarget::Host),
            TargetKind::None => Ok(ToolTarget::None),
        }
    }

    /// Classify the call, escalating the declared risk for a command or a SQL
    /// statement carried in the arguments.
    pub fn assess(&self, arguments: &Value) -> Result<RiskAssessment, Error> {
        let mut risk = self.risk;
        let mut reasons: Vec<&'static str> = Vec::new();
        match self.argument_risk {
            ArgumentRisk::None => {}
            ArgumentRisk::Command => match arguments.get("command").and_then(Value::as_str) {
                Some(command) => {
                    let classified = classify_command(command)?;
                    risk = risk.max(classified.risk());
                    reasons.extend_from_slice(classified.reasons());
                }
                None => return Err(Error::InvalidInput),
            },
            ArgumentRisk::Sql => match arguments.get("sql").and_then(Value::as_str) {
                Some(sql) => {
                    let classified = classify_sql(sql)?;
                    risk = risk.max(classified.risk());
                    reasons.extend_from_slice(classified.reasons());
                }
                None => return Err(Error::InvalidInput),
            },
        }
        if risk > self.risk && reasons.is_empty() {
            reasons.push("argument_risk");
        }
        Ok(RiskAssessment::new(risk, reasons))
    }
}

/// The result of one tool execution.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct ToolOutcome {
    text: String,
    is_error: bool,
}

impl ToolOutcome {
    pub fn success(text: impl Into<String>) -> Self {
        Self {
            text: text.into(),
            is_error: false,
        }
    }

    pub fn error(text: impl Into<String>) -> Self {
        Self {
            text: text.into(),
            is_error: true,
        }
    }

    pub fn text(&self) -> &str {
        &self.text
    }

    pub const fn is_error(&self) -> bool {
        self.is_error
    }
}

/// The capability adapter that performs a tool call.
pub trait ToolExecutor: Send + Sync {
    fn execute<'a>(&'a self, execution: &'a ToolExecution<'a>)
    -> CapabilityFuture<'a, ToolOutcome>;
}

struct Entry {
    definition: ToolDefinition,
    executor: Arc<dyn ToolExecutor>,
}

/// The tools available to one agent.
#[derive(Default)]
pub struct ToolRegistry {
    entries: Mutex<Vec<Entry>>,
}

impl ToolRegistry {
    pub fn new() -> Self {
        Self::default()
    }

    pub fn register(
        &self,
        definition: ToolDefinition,
        executor: Arc<dyn ToolExecutor>,
    ) -> Result<(), Error> {
        let mut entries = lock(&self.entries);
        if entries
            .iter()
            .any(|entry| entry.definition.name == definition.name)
        {
            return Err(Error::Conflict);
        }
        if entries.len() >= MAX_REGISTERED_TOOLS {
            return Err(Error::ResourceExhausted);
        }
        entries.push(Entry {
            definition,
            executor,
        });
        Ok(())
    }

    pub fn definitions(&self) -> Vec<ToolDefinition> {
        lock(&self.entries)
            .iter()
            .map(|entry| entry.definition.clone())
            .collect()
    }

    pub fn definition(&self, name: &str) -> Option<ToolDefinition> {
        lock(&self.entries)
            .iter()
            .find(|entry| entry.definition.name() == name)
            .map(|entry| entry.definition.clone())
    }

    pub fn find(&self, name: &str) -> Option<(ToolDefinition, Arc<dyn ToolExecutor>)> {
        lock(&self.entries)
            .iter()
            .find(|entry| entry.definition.name() == name)
            .map(|entry| (entry.definition.clone(), entry.executor.clone()))
    }

    /// Run one call through its executor.
    pub fn execute<'a>(
        &'a self,
        execution: &'a ToolExecution<'a>,
    ) -> CapabilityFuture<'a, ToolOutcome> {
        let found = self.find(execution.call().name());
        Box::pin(async move {
            match found {
                Some((_, executor)) => executor.execute(execution).await,
                None => Err(Error::NotFound),
            }
        })
    }

    pub fn len(&self) -> usize {
        lock(&self.entries).len()
    }

    pub fn is_empty(&self) -> bool {
        self.len() == 0
    }
}

impl fmt::Debug for ToolRegistry {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter
            .debug_struct("ToolRegistry")
            .field("tools", &self.len())
            .finish()
    }
}

/// The tool contracts for terminal, database, file and host capabilities.
///
/// The definitions are contracts only. A client registers an executor for a
/// definition when the matching adapter is available, and the approval policy
/// still decides whether the call runs.
pub fn standard_definitions() -> Result<Vec<ToolDefinition>, Error> {
    let session = json!({
        "type": "object",
        "properties": {
            "session_id": {"type": "string", "minLength": 32, "maxLength": 32},
            "max_bytes": {"type": "integer", "minimum": 1, "maximum": 65536},
        },
        "required": ["session_id"],
        "additionalProperties": false,
    });
    let session_input = json!({
        "type": "object",
        "properties": {
            "session_id": {"type": "string", "minLength": 32, "maxLength": 32},
            "text": {"type": "string", "minLength": 1, "maxLength": 4096},
        },
        "required": ["session_id", "text"],
        "additionalProperties": false,
    });
    let session_command = json!({
        "type": "object",
        "properties": {
            "session_id": {"type": "string", "minLength": 32, "maxLength": 32},
            "command": {"type": "string", "minLength": 1, "maxLength": 8192},
        },
        "required": ["session_id", "command"],
        "additionalProperties": false,
    });
    let query = json!({
        "type": "object",
        "properties": {
            "connection_id": {"type": "string", "minLength": 32, "maxLength": 32},
            "sql": {"type": "string", "minLength": 1, "maxLength": 8192},
            "max_rows": {"type": "integer", "minimum": 1, "maximum": 10000},
        },
        "required": ["connection_id", "sql"],
        "additionalProperties": false,
    });
    let file_read = json!({
        "type": "object",
        "properties": {
            "path": {"type": "string", "minLength": 1, "maxLength": 4096},
            "max_bytes": {"type": "integer", "minimum": 1, "maximum": 65536},
        },
        "required": ["path"],
        "additionalProperties": false,
    });
    let file_write = json!({
        "type": "object",
        "properties": {
            "path": {"type": "string", "minLength": 1, "maxLength": 4096},
            "text": {"type": "string", "minLength": 1, "maxLength": 65536},
        },
        "required": ["path", "text"],
        "additionalProperties": false,
    });
    let host_probe = json!({
        "type": "object",
        "properties": {
            "host": {"type": "string", "minLength": 1, "maxLength": 253},
            "port": {"type": "integer", "minimum": 1, "maximum": 65535},
        },
        "required": ["host"],
        "additionalProperties": false,
    });
    let container_logs = json!({
        "type": "object",
        "properties": {
            "connection_id": {"type": "string", "minLength": 32, "maxLength": 32},
            "container": {"type": "string", "minLength": 1, "maxLength": 128},
            "max_bytes": {"type": "integer", "minimum": 1, "maximum": 65536},
        },
        "required": ["connection_id", "container"],
        "additionalProperties": false,
    });
    Ok(vec![
        ToolDefinition::new(
            "terminal.read",
            "Read bounded recent output from a terminal session.",
            session,
            RiskClass::ReadOnly,
            TargetKind::Session,
        )?,
        ToolDefinition::new(
            "terminal.send",
            "Send text input to a terminal session.",
            session_input,
            RiskClass::Mutating,
            TargetKind::Session,
        )?,
        ToolDefinition::new(
            "ssh.exec",
            "Run a shell command on an SSH session.",
            session_command,
            RiskClass::Destructive,
            TargetKind::Session,
        )?
        .with_argument_risk(ArgumentRisk::Command),
        ToolDefinition::new(
            "database.query",
            "Run a SQL statement through a database connection.",
            query,
            RiskClass::ReadOnly,
            TargetKind::Connection,
        )?
        .with_argument_risk(ArgumentRisk::Sql),
        ToolDefinition::new(
            "files.read",
            "Read a bounded text file inside a granted workspace root.",
            file_read,
            RiskClass::ReadOnly,
            TargetKind::Path,
        )?,
        ToolDefinition::new(
            "files.write",
            "Write a text file inside a granted workspace root.",
            file_write,
            RiskClass::Mutating,
            TargetKind::Path,
        )?,
        ToolDefinition::new(
            "host.probe",
            "Probe a host and port through the authorized diagnostics service.",
            host_probe,
            RiskClass::ReadOnly,
            TargetKind::Host,
        )?,
        ToolDefinition::new(
            "containers.logs",
            "Read bounded logs from a container.",
            container_logs,
            RiskClass::ReadOnly,
            TargetKind::Connection,
        )?,
    ])
}

#[cfg(test)]
mod tests {
    use serde_json::json;

    use super::*;
    use crate::{context::ToolCall, runtime::CallScope};
    use termera_domain::{Owner, TenantId, UserId};

    fn owner() -> Owner {
        Owner {
            tenant_id: TenantId::new(1).unwrap(),
            user_id: UserId::new(1).unwrap(),
        }
    }

    struct Echo;

    impl ToolExecutor for Echo {
        fn execute<'a>(
            &'a self,
            execution: &'a ToolExecution<'a>,
        ) -> CapabilityFuture<'a, ToolOutcome> {
            Box::pin(async move {
                execution.check()?;
                Ok(ToolOutcome::success(format!(
                    "{} {}",
                    execution.definition().name(),
                    execution.call().arguments()
                )))
            })
        }
    }

    fn definition() -> ToolDefinition {
        ToolDefinition::new(
            "terminal.read",
            "Read terminal output",
            json!({"type": "object", "properties": {"session_id": {"type": "string"}}}),
            RiskClass::ReadOnly,
            TargetKind::Session,
        )
        .unwrap()
    }

    #[test]
    fn definitions_validate_names_and_schemas() {
        assert!(definition().name() == "terminal.read");
        assert!(
            ToolDefinition::new(
                "Terminal.Read",
                "x",
                json!({"type": "object"}),
                RiskClass::ReadOnly,
                TargetKind::None
            )
            .is_err()
        );
        assert!(
            ToolDefinition::new(
                "terminal.read",
                "",
                json!({"type": "object"}),
                RiskClass::ReadOnly,
                TargetKind::None
            )
            .is_err()
        );
    }

    #[test]
    fn calls_resolve_targets_and_escalate_command_risk() {
        let definition = ToolDefinition::new(
            "ssh.exec",
            "Run a command",
            json!({
                "type": "object",
                "properties": {
                    "session_id": {"type": "string"},
                    "command": {"type": "string"}
                },
                "required": ["session_id", "command"]
            }),
            RiskClass::Mutating,
            TargetKind::Session,
        )
        .unwrap()
        .with_argument_risk(ArgumentRisk::Command);
        let session = termera_domain::SessionId::new(1).unwrap().to_string();
        let arguments = json!({"session_id": session, "command": "rm -rf /tmp/x"});
        assert!(matches!(
            definition.target_for(&arguments),
            Ok(ToolTarget::Session(_))
        ));
        assert_eq!(
            definition.assess(&arguments).unwrap().risk(),
            RiskClass::Destructive
        );
        assert_eq!(
            definition.assess(&json!({"session_id": "x"})),
            Err(Error::InvalidInput)
        );
    }

    #[test]
    fn registry_rejects_duplicates_and_executes_known_tools() {
        let registry = ToolRegistry::new();
        registry.register(definition(), Arc::new(Echo)).unwrap();
        assert_eq!(
            registry.register(definition(), Arc::new(Echo)),
            Err(Error::Conflict)
        );
        assert_eq!(registry.len(), 1);
        let scope = CallScope::with_timeout(owner(), std::time::Duration::from_secs(5));
        let mut grants = ScopeGrant::new(owner());
        let session = termera_domain::SessionId::new(1).unwrap();
        grants.allow_session(session).unwrap();
        let call = ToolCall::new(
            "call_1",
            "terminal.read",
            json!({"session_id": session.to_string()}),
        )
        .unwrap();
        let target = ToolTarget::Session(session);
        let definition = definition();
        let execution = ToolExecution::new(&scope, &grants, &target, &call, &definition);
        let outcome = futures_block(registry.execute(&execution)).unwrap();
        assert!(!outcome.is_error());
        assert!(outcome.text().contains("terminal.read"));
    }

    fn futures_block<T>(future: CapabilityFuture<'_, T>) -> Result<T, Error>
    where
        T: Send,
    {
        tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()
            .unwrap()
            .block_on(future)
    }

    #[test]
    fn database_risk_comes_from_the_statement() {
        let definition = standard_definitions()
            .unwrap()
            .into_iter()
            .find(|tool| tool.name() == "database.query")
            .unwrap();
        let connection = termera_domain::ConnectionId::new(1).unwrap().to_string();
        let assess = |sql: &str| {
            definition
                .assess(&json!({"connection_id": connection.clone(), "sql": sql}))
                .unwrap()
                .risk()
        };
        assert_eq!(assess("SELECT * FROM users"), RiskClass::ReadOnly);
        assert_eq!(assess("INSERT INTO users VALUES (1)"), RiskClass::Mutating);
        assert_eq!(
            assess("EXPLAIN ANALYZE DELETE FROM users"),
            RiskClass::Mutating
        );
        assert_eq!(assess("PRAGMA user_version(7)"), RiskClass::Mutating);
        assert_eq!(assess("PRAGMA journal_mode(WAL)"), RiskClass::Mutating);
        assert_eq!(assess("PRAGMA user_version"), RiskClass::ReadOnly);
        assert_eq!(
            assess("SELECT * INTO new_table FROM users"),
            RiskClass::Mutating
        );
        assert_eq!(
            assess("SELECT * INTO OUTFILE '/tmp/users.csv' FROM users"),
            RiskClass::Mutating
        );
        assert_eq!(assess("SELECT 'into' FROM users"), RiskClass::ReadOnly);
        assert_eq!(
            assess("/*!50000 DROP TABLE users */"),
            RiskClass::Destructive
        );
        assert_eq!(assess("DROP TABLE users"), RiskClass::Destructive);
    }

    #[test]
    fn ssh_exec_is_destructive_even_for_a_read_only_command() {
        let definition = standard_definitions()
            .unwrap()
            .into_iter()
            .find(|tool| tool.name() == "ssh.exec")
            .unwrap();
        let session = termera_domain::SessionId::new(1).unwrap().to_string();
        let assessment = definition
            .assess(&json!({"session_id": session, "command": "ls"}))
            .unwrap();
        assert_eq!(assessment.risk(), RiskClass::Destructive);
    }

    #[test]
    fn the_standard_catalog_is_valid() {
        let definitions = standard_definitions().unwrap();
        assert!(definitions.len() >= 8);
        assert!(
            definitions
                .iter()
                .any(|tool| tool.name() == "database.query")
        );
    }
}
