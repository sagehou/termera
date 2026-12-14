// SPDX-License-Identifier: GPL-3.0-only

//! The MCP client: handshake, discovery, bounded calls and cancellation.

use std::sync::{Arc, Mutex};

use serde_json::{Value, json};
use termera_domain::{CapabilityFuture, Error, Owner};
use tokio::sync::Mutex as AsyncMutex;

use super::{
    jsonrpc::{
        JsonRpcError, JsonRpcFrame, JsonRpcId, JsonRpcNotification, JsonRpcRequest,
        JsonRpcResponse, METHOD_NOT_FOUND, parse_bytes,
    },
    transport::{MAX_FRAME_BYTES, McpTransport},
};
use crate::{
    audit::{AuditCategory, AuditLog},
    bounded::{bounded_bytes, bounded_text},
    redact::redact_text,
    runtime::CallScope,
    secret::SecretText,
    sync::lock,
    tools::{
        RiskClass, TargetKind, ToolDefinition, ToolExecution, ToolExecutor, ToolOutcome,
        ToolRegistry, valid_tool_name, validate, validate_schema,
    },
};

/// Default MCP protocol version this client speaks.
pub const PROTOCOL_VERSION: &str = "2025-06-18";
/// Protocol versions this client accepts from a server.
pub const SUPPORTED_PROTOCOL_VERSIONS: [&str; 2] = ["2025-06-18", "2024-11-05"];
/// Client identity sent during the handshake.
pub const CLIENT_NAME: &str = "termera";
/// Longest text result kept from one MCP call.
pub const MAX_RESULT_BYTES: usize = 64 * 1024;
/// Most tools accepted from one server.
pub const MAX_TOOLS: usize = 256;
/// Most resources accepted from one server.
pub const MAX_RESOURCES: usize = 128;
/// Most prompts accepted from one server.
pub const MAX_PROMPTS: usize = 64;
/// Most pages followed for one listing.
pub const MAX_PAGES: usize = 8;

/// The server's handshake answer.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct McpServerInfo {
    name: String,
    version: String,
    protocol_version: String,
    supports_tools: bool,
    supports_resources: bool,
    supports_prompts: bool,
}

impl McpServerInfo {
    pub fn name(&self) -> &str {
        &self.name
    }

    pub fn version(&self) -> &str {
        &self.version
    }

    pub fn protocol_version(&self) -> &str {
        &self.protocol_version
    }

    pub const fn supports_tools(&self) -> bool {
        self.supports_tools
    }

    pub const fn supports_resources(&self) -> bool {
        self.supports_resources
    }

    pub const fn supports_prompts(&self) -> bool {
        self.supports_prompts
    }
}

/// One tool the server advertises.
#[derive(Clone, Debug, PartialEq)]
pub struct McpTool {
    name: String,
    description: String,
    schema: Value,
}

impl McpTool {
    pub fn name(&self) -> &str {
        &self.name
    }

    pub fn description(&self) -> &str {
        &self.description
    }

    pub fn schema(&self) -> &Value {
        &self.schema
    }
}

/// One resource the server advertises.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct McpResource {
    uri: String,
    name: String,
    mime_type: Option<String>,
}

impl McpResource {
    pub fn uri(&self) -> &str {
        &self.uri
    }

    pub fn name(&self) -> &str {
        &self.name
    }

    pub fn mime_type(&self) -> Option<&str> {
        self.mime_type.as_deref()
    }
}

/// The text content of one resource.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct McpResourceContent {
    uri: String,
    mime_type: Option<String>,
    text: String,
}

impl McpResourceContent {
    pub fn uri(&self) -> &str {
        &self.uri
    }

    pub fn mime_type(&self) -> Option<&str> {
        self.mime_type.as_deref()
    }

    pub fn text(&self) -> &str {
        &self.text
    }
}

/// One prompt the server advertises.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct McpPrompt {
    name: String,
    description: String,
}

impl McpPrompt {
    pub fn name(&self) -> &str {
        &self.name
    }

    pub fn description(&self) -> &str {
        &self.description
    }
}

/// What one enabled server may expose.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct McpPolicy {
    enabled: bool,
    allow_tools: bool,
    allow_resources: bool,
    allow_prompts: bool,
    tool_risk: RiskClass,
    max_tools: usize,
    max_result_bytes: usize,
    allowed_tools: Vec<String>,
}

impl McpPolicy {
    pub fn new() -> Self {
        Self {
            enabled: false,
            allow_tools: true,
            allow_resources: false,
            allow_prompts: true,
            tool_risk: RiskClass::Mutating,
            max_tools: 64,
            max_result_bytes: MAX_RESULT_BYTES,
            allowed_tools: Vec::new(),
        }
    }

    /// A server the operator enabled in Settings, with tools and prompts only.
    pub fn enabled() -> Self {
        Self {
            enabled: true,
            ..Self::new()
        }
    }

    pub const fn with_enabled(mut self, enabled: bool) -> Self {
        self.enabled = enabled;
        self
    }

    pub const fn with_tools(mut self, allow: bool) -> Self {
        self.allow_tools = allow;
        self
    }

    pub const fn with_resources(mut self, allow: bool) -> Self {
        self.allow_resources = allow;
        self
    }

    pub const fn with_prompts(mut self, allow: bool) -> Self {
        self.allow_prompts = allow;
        self
    }

    /// The risk MCP tools carry. The default is a mutation, so the approval
    /// policy still confirms it.
    pub const fn with_tool_risk(mut self, risk: RiskClass) -> Self {
        self.tool_risk = risk;
        self
    }

    pub fn with_max_tools(mut self, max: usize) -> Result<Self, Error> {
        if max == 0 || max > MAX_TOOLS {
            return Err(Error::InvalidInput);
        }
        self.max_tools = max;
        Ok(self)
    }

    pub fn with_max_result_bytes(mut self, max: usize) -> Result<Self, Error> {
        if max == 0 || max > MAX_RESULT_BYTES {
            return Err(Error::InvalidInput);
        }
        self.max_result_bytes = max;
        Ok(self)
    }

    /// Limit the server tools the agent may call. An empty list allows the
    /// tools reported by the server within the other limits.
    pub fn with_allowed_tools(mut self, tools: &[&str]) -> Result<Self, Error> {
        if tools.len() > 64 {
            return Err(Error::ResourceExhausted);
        }
        let mut allowed = Vec::new();
        for tool in tools {
            if !valid_tool_id(tool) {
                return Err(Error::InvalidInput);
            }
            if !allowed.iter().any(|existing| existing == tool) {
                allowed.push((*tool).to_owned());
            }
        }
        self.allowed_tools = allowed;
        Ok(self)
    }

    pub const fn is_enabled(&self) -> bool {
        self.enabled
    }

    pub const fn tools_allowed(&self) -> bool {
        self.allow_tools
    }

    pub const fn resources_allowed(&self) -> bool {
        self.allow_resources
    }

    pub const fn prompts_allowed(&self) -> bool {
        self.allow_prompts
    }

    pub const fn tool_risk(&self) -> RiskClass {
        self.tool_risk
    }

    pub const fn max_tools(&self) -> usize {
        self.max_tools
    }

    pub const fn max_result_bytes(&self) -> usize {
        self.max_result_bytes
    }

    pub fn allowed_tools(&self) -> &[String] {
        &self.allowed_tools
    }

    pub fn permits_tool(&self, name: &str) -> bool {
        self.allowed_tools.is_empty() || self.allowed_tools.iter().any(|tool| tool == name)
    }
}

impl Default for McpPolicy {
    fn default() -> Self {
        Self::new()
    }
}

/// The credential a transport should present for this server.
#[derive(Debug, Default)]
pub enum McpAuth {
    #[default]
    None,
    Token(SecretText),
}

impl McpAuth {
    pub fn token(&self) -> Option<&SecretText> {
        match self {
            Self::None => None,
            Self::Token(token) => Some(token),
        }
    }
}

struct ClientState {
    enabled: bool,
    initialized: bool,
    info: Option<McpServerInfo>,
    tools: Vec<McpTool>,
    next_id: u64,
}

/// The configuration of one MCP server connection.
pub struct McpClientConfig {
    pub owner: Owner,
    pub server: String,
    pub transport: Arc<dyn McpTransport>,
    pub policy: McpPolicy,
    pub auth: McpAuth,
    pub audit: Arc<AuditLog>,
    pub max_message_bytes: usize,
}

/// A client bound to one MCP server.
pub struct McpClient {
    owner: Owner,
    server: String,
    transport: Arc<dyn McpTransport>,
    policy: McpPolicy,
    auth: McpAuth,
    audit: Arc<AuditLog>,
    max_message_bytes: usize,
    state: Mutex<ClientState>,
    in_flight: AsyncMutex<()>,
}

impl McpClient {
    pub fn new(config: McpClientConfig) -> Result<Self, Error> {
        if !valid_tool_name(&config.server) {
            return Err(Error::InvalidInput);
        }
        if config.max_message_bytes < 1024 || config.max_message_bytes > MAX_FRAME_BYTES {
            return Err(Error::InvalidInput);
        }
        let enabled = config.policy.enabled;
        Ok(Self {
            owner: config.owner,
            server: config.server,
            transport: config.transport,
            policy: config.policy,
            auth: config.auth,
            audit: config.audit,
            max_message_bytes: config.max_message_bytes,
            state: Mutex::new(ClientState {
                enabled,
                initialized: false,
                info: None,
                tools: Vec::new(),
                next_id: 0,
            }),
            in_flight: AsyncMutex::new(()),
        })
    }

    pub fn server(&self) -> &str {
        &self.server
    }

    pub const fn owner(&self) -> Owner {
        self.owner
    }

    pub fn policy(&self) -> &McpPolicy {
        &self.policy
    }

    /// The credential a transport adapter presents for this server.
    pub fn auth(&self) -> &McpAuth {
        &self.auth
    }

    pub fn server_info(&self) -> Option<McpServerInfo> {
        lock(&self.state).info.clone()
    }

    pub fn tools(&self) -> Vec<McpTool> {
        lock(&self.state).tools.clone()
    }

    /// Revoke the server until the operator enables it again.
    pub fn disable(&self) {
        let mut state = lock(&self.state);
        state.enabled = false;
        state.initialized = false;
        state.tools.clear();
        drop(state);
        self.audit.record(
            self.owner,
            AuditCategory::Mcp,
            "mcp.disable",
            "disabled",
            Some(&self.server),
        );
    }

    /// Perform the handshake and record the server capabilities.
    pub async fn initialize(&self, scope: &CallScope) -> Result<McpServerInfo, Error> {
        self.check_enabled()?;
        self.check_scope(scope)?;
        if let Some(info) = self.server_info() {
            return Ok(info);
        }
        self.transport.authenticate(&self.auth).await?;
        let params = json!({
            "protocolVersion": PROTOCOL_VERSION,
            "capabilities": {},
            "clientInfo": {"name": CLIENT_NAME, "version": env!("CARGO_PKG_VERSION")},
        });
        let result = self
            .request(scope, "initialize", Some(params))
            .await
            .inspect_err(|_| {
                self.audit.record(
                    self.owner,
                    AuditCategory::Mcp,
                    "mcp.initialize",
                    "error",
                    Some(&self.server),
                );
            })?;
        let protocol_version = result
            .get("protocolVersion")
            .and_then(Value::as_str)
            .ok_or(Error::Unavailable)?;
        if !SUPPORTED_PROTOCOL_VERSIONS.contains(&protocol_version) {
            return Err(Error::Unsupported);
        }
        let info = McpServerInfo {
            name: bounded_text(
                result
                    .pointer("/serverInfo/name")
                    .and_then(Value::as_str)
                    .unwrap_or("mcp server"),
                120,
            ),
            version: bounded_text(
                result
                    .pointer("/serverInfo/version")
                    .and_then(Value::as_str)
                    .unwrap_or("unknown"),
                64,
            ),
            protocol_version: protocol_version.to_owned(),
            supports_tools: result.pointer("/capabilities/tools").is_some(),
            supports_resources: result.pointer("/capabilities/resources").is_some(),
            supports_prompts: result.pointer("/capabilities/prompts").is_some(),
        };
        let notification = JsonRpcNotification::new("notifications/initialized", None)?;
        self.send_value(&notification.to_value()).await?;
        {
            let mut state = lock(&self.state);
            state.info = Some(info.clone());
            state.initialized = true;
        }
        self.audit.record(
            self.owner,
            AuditCategory::Mcp,
            "mcp.initialize",
            "ok",
            Some(&format!("{} {}", self.server, info.protocol_version())),
        );
        Ok(info)
    }

    /// List the server tools, bounded by the policy and the pagination limit.
    pub async fn list_tools(&self, scope: &CallScope) -> Result<Vec<McpTool>, Error> {
        self.check_scope(scope)?;
        let info = self.initialized_info()?;
        if !self.policy.allow_tools || !info.supports_tools {
            return Err(Error::Unsupported);
        }
        let mut tools: Vec<McpTool> = Vec::new();
        let mut cursor: Option<String> = None;
        for _ in 0..MAX_PAGES {
            let params = match &cursor {
                Some(cursor) => json!({"cursor": cursor}),
                None => json!({}),
            };
            let result = self.request(scope, "tools/list", Some(params)).await?;
            if let Some(list) = result.get("tools").and_then(Value::as_array) {
                for value in list {
                    let Some(tool) = parse_tool(value) else {
                        self.audit.record(
                            self.owner,
                            AuditCategory::Mcp,
                            "mcp.tool.invalid",
                            "rejected",
                            Some(&self.server),
                        );
                        continue;
                    };
                    if tools.len() >= self.policy.max_tools {
                        break;
                    }
                    if !tools.iter().any(|existing| existing.name == tool.name) {
                        tools.push(tool);
                    }
                }
            }
            cursor = result
                .get("nextCursor")
                .and_then(Value::as_str)
                .filter(|cursor| !cursor.is_empty() && cursor.len() <= 256)
                .map(str::to_owned);
            if cursor.is_none() || tools.len() >= self.policy.max_tools {
                break;
            }
        }
        lock(&self.state).tools = tools.clone();
        self.audit.record(
            self.owner,
            AuditCategory::Mcp,
            "mcp.tools",
            "ok",
            Some(&format!("{} {}", self.server, tools.len())),
        );
        Ok(tools)
    }

    /// Call one server tool after validating its arguments.
    pub async fn call_tool(
        &self,
        scope: &CallScope,
        name: &str,
        arguments: Value,
    ) -> Result<ToolOutcome, Error> {
        self.check_scope(scope)?;
        let info = self.initialized_info()?;
        if !self.policy.allow_tools || !info.supports_tools {
            return Err(Error::PermissionDenied);
        }
        if !valid_tool_id(name) {
            return Err(Error::InvalidInput);
        }
        if !self.policy.permits_tool(name) {
            return Err(Error::PermissionDenied);
        }
        let tool = self
            .tools()
            .into_iter()
            .find(|tool| tool.name == name)
            .ok_or(Error::NotFound)?;
        if validate(&tool.schema, &arguments).is_err() {
            return Err(Error::InvalidInput);
        }
        let result = self
            .request(
                scope,
                "tools/call",
                Some(json!({"name": name, "arguments": arguments})),
            )
            .await?;
        let is_error = result
            .get("isError")
            .and_then(Value::as_bool)
            .unwrap_or(false);
        let mut text = String::new();
        if let Some(content) = result.get("content").and_then(Value::as_array) {
            for item in content {
                if item.get("type").and_then(Value::as_str) != Some("text") {
                    continue;
                }
                if let Some(chunk) = item.get("text").and_then(Value::as_str) {
                    text.push_str(chunk);
                    text.push('\n');
                    if text.len() > self.policy.max_result_bytes {
                        return Err(Error::ResourceExhausted);
                    }
                }
            }
        }
        if text.is_empty()
            && let Some(structured) = result.get("structuredContent")
            && let Ok(encoded) = serde_json::to_string(structured)
        {
            text = encoded;
        }
        if text.is_empty() {
            return Ok(ToolOutcome::error("tool returned no text content"));
        }
        let text = bounded_bytes(&redact_text(&text), self.policy.max_result_bytes);
        self.audit.record(
            self.owner,
            AuditCategory::Mcp,
            "mcp.call",
            if is_error { "error" } else { "ok" },
            Some(&format!("{} {name}", self.server)),
        );
        Ok(if is_error {
            ToolOutcome::error(text)
        } else {
            ToolOutcome::success(text)
        })
    }

    /// List resources, bounded by the policy.
    pub async fn list_resources(&self, scope: &CallScope) -> Result<Vec<McpResource>, Error> {
        self.check_scope(scope)?;
        let info = self.initialized_info()?;
        if !self.policy.allow_resources || !info.supports_resources {
            return Err(Error::PermissionDenied);
        }
        let result = self
            .request(scope, "resources/list", Some(json!({})))
            .await?;
        let mut resources = Vec::new();
        if let Some(list) = result.get("resources").and_then(Value::as_array) {
            for value in list {
                if resources.len() >= MAX_RESOURCES {
                    break;
                }
                let Some(uri) = value.get("uri").and_then(Value::as_str) else {
                    continue;
                };
                let Some(name) = value.get("name").and_then(Value::as_str) else {
                    continue;
                };
                if uri.len() > 2_048 || uri.chars().any(char::is_control) || name.len() > 128 {
                    continue;
                }
                resources.push(McpResource {
                    uri: uri.to_owned(),
                    name: name.to_owned(),
                    mime_type: value
                        .get("mimeType")
                        .and_then(Value::as_str)
                        .filter(|mime| mime.len() <= 128)
                        .map(str::to_owned),
                });
            }
        }
        self.audit.record(
            self.owner,
            AuditCategory::Mcp,
            "mcp.resources",
            "ok",
            Some(&format!("{} {}", self.server, resources.len())),
        );
        Ok(resources)
    }

    /// Read one text resource. Binary content is unsupported.
    pub async fn read_resource(
        &self,
        scope: &CallScope,
        uri: &str,
    ) -> Result<McpResourceContent, Error> {
        self.check_scope(scope)?;
        let info = self.initialized_info()?;
        if !self.policy.allow_resources || !info.supports_resources {
            return Err(Error::PermissionDenied);
        }
        if uri.is_empty() || uri.len() > 2_048 || uri.chars().any(char::is_control) {
            return Err(Error::InvalidInput);
        }
        let result = self
            .request(scope, "resources/read", Some(json!({"uri": uri})))
            .await?;
        let Some(content) = result
            .get("contents")
            .and_then(Value::as_array)
            .and_then(|contents| contents.first())
        else {
            return Err(Error::NotFound);
        };
        if content.get("blob").is_some() {
            return Err(Error::Unsupported);
        }
        let Some(text) = content.get("text").and_then(Value::as_str) else {
            return Err(Error::Unsupported);
        };
        let text = bounded_bytes(&redact_text(text), self.policy.max_result_bytes);
        self.audit.record(
            self.owner,
            AuditCategory::Mcp,
            "mcp.resource",
            "ok",
            Some(&format!("{} {uri}", self.server)),
        );
        Ok(McpResourceContent {
            uri: uri.to_owned(),
            mime_type: content
                .get("mimeType")
                .and_then(Value::as_str)
                .filter(|mime| mime.len() <= 128)
                .map(str::to_owned),
            text,
        })
    }

    /// List prompts, bounded by the policy.
    pub async fn list_prompts(&self, scope: &CallScope) -> Result<Vec<McpPrompt>, Error> {
        self.check_scope(scope)?;
        let info = self.initialized_info()?;
        if !self.policy.allow_prompts || !info.supports_prompts {
            return Err(Error::PermissionDenied);
        }
        let result = self.request(scope, "prompts/list", Some(json!({}))).await?;
        let mut prompts = Vec::new();
        if let Some(list) = result.get("prompts").and_then(Value::as_array) {
            for value in list {
                if prompts.len() >= MAX_PROMPTS {
                    break;
                }
                let Some(name) = value.get("name").and_then(Value::as_str) else {
                    continue;
                };
                if !valid_tool_id(name) {
                    continue;
                }
                prompts.push(McpPrompt {
                    name: name.to_owned(),
                    description: bounded_text(
                        value
                            .get("description")
                            .and_then(Value::as_str)
                            .unwrap_or_default(),
                        240,
                    ),
                });
            }
        }
        self.audit.record(
            self.owner,
            AuditCategory::Mcp,
            "mcp.prompts",
            "ok",
            Some(&format!("{} {}", self.server, prompts.len())),
        );
        Ok(prompts)
    }

    /// Build registry definitions for the discovered tools.
    pub fn definitions(&self) -> Vec<ToolDefinition> {
        let mut definitions = Vec::new();
        for tool in self.tools() {
            let name = namespaced(&self.server, &tool.name);
            let description = format!("MCP server {}: {}", self.server, tool.description);
            if let Ok(definition) = ToolDefinition::new(
                &name,
                &description,
                tool.schema.clone(),
                self.policy.tool_risk,
                TargetKind::None,
            ) {
                definitions.push(definition);
            }
        }
        definitions
    }

    /// Register every discovered tool with `registry`.
    ///
    /// The executor routes the namespaced name back to the server and runs the
    /// call under the same dispatch checks as a local tool.
    pub fn register_into(self: &Arc<Self>, registry: &ToolRegistry) -> Result<usize, Error> {
        let executor = Arc::new(McpToolExecutor {
            client: self.clone(),
        });
        let mut registered = 0_usize;
        for definition in self.definitions() {
            registry.register(definition, executor.clone())?;
            registered += 1;
        }
        Ok(registered)
    }

    fn check_scope(&self, scope: &CallScope) -> Result<(), Error> {
        scope.check()?;
        if scope.owner() != self.owner {
            return Err(Error::PermissionDenied);
        }
        Ok(())
    }

    fn initialized_info(&self) -> Result<McpServerInfo, Error> {
        self.check_enabled()?;
        let state = lock(&self.state);
        if !state.initialized {
            return Err(Error::Conflict);
        }
        state.info.clone().ok_or(Error::Conflict)
    }

    fn check_enabled(&self) -> Result<(), Error> {
        let state = lock(&self.state);
        if !self.policy.enabled || !state.enabled {
            return Err(Error::PermissionDenied);
        }
        Ok(())
    }

    async fn request(
        &self,
        scope: &CallScope,
        method: &str,
        params: Option<Value>,
    ) -> Result<Value, Error> {
        self.check_enabled()?;
        self.check_scope(scope)?;
        let _guard = tokio::select! {
            guard = self.in_flight.lock() => guard,
            error = scope.interrupted() => return Err(error),
        };
        // Admission may have changed while another request owned the stream.
        self.check_enabled()?;
        self.check_scope(scope)?;
        let id = {
            let mut state = lock(&self.state);
            state.next_id = state.next_id.saturating_add(1);
            JsonRpcId::Number(state.next_id)
        };
        let request = JsonRpcRequest::new(id.clone(), method, params)?;
        self.send_value(&request.to_value()).await?;
        loop {
            match self.receive(scope).await {
                Ok(Some(JsonRpcFrame::Response(response))) if response.id() == &id => {
                    if let Some(error) = response.error() {
                        return Err(error.domain_error());
                    }
                    return Ok(response.result().cloned().unwrap_or(Value::Null));
                }
                Ok(Some(JsonRpcFrame::Request(request))) => {
                    let response = JsonRpcResponse::failure(
                        request.id().clone(),
                        JsonRpcError::new(METHOD_NOT_FOUND, "the client does not serve requests"),
                    );
                    self.send_value(&response.to_value()).await?;
                }
                Ok(Some(_)) => {}
                Ok(None) => return Err(Error::Unavailable),
                Err(error @ (Error::Cancelled | Error::DeadlineExceeded)) => {
                    self.send_cancelled(&id, error).await;
                    return Err(error);
                }
                Err(error) => return Err(error),
            }
        }
    }

    async fn receive(&self, scope: &CallScope) -> Result<Option<JsonRpcFrame>, Error> {
        tokio::select! {
            biased;
            error = scope.interrupted() => Err(error),
            result = self.transport.receive() => {
                let Some(bytes) = result? else { return Ok(None) };
                parse_bytes(&bytes, self.max_message_bytes)
                    .map(Some)
                    .map_err(|error| error.domain_error())
            }
        }
    }

    async fn send_value(&self, value: &Value) -> Result<(), Error> {
        let encoded = serde_json::to_vec(value).map_err(|_| Error::Internal)?;
        if encoded.len() > self.max_message_bytes {
            return Err(Error::ResourceExhausted);
        }
        self.transport.send(encoded).await
    }

    async fn send_cancelled(&self, id: &JsonRpcId, error: Error) {
        let reason = match error {
            Error::DeadlineExceeded => "deadline_exceeded",
            _ => "cancelled",
        };
        let Ok(notification) = JsonRpcNotification::new(
            "notifications/cancelled",
            Some(json!({"requestId": id.to_value(), "reason": reason})),
        ) else {
            return;
        };
        if self.send_value(&notification.to_value()).await.is_err() {
            self.audit.record(
                self.owner,
                AuditCategory::Mcp,
                "mcp.cancel",
                "send_failed",
                None,
            );
        }
    }
}

/// Executes namespaced MCP tools through the registered client.
struct McpToolExecutor {
    client: Arc<McpClient>,
}

impl ToolExecutor for McpToolExecutor {
    fn execute<'a>(
        &'a self,
        execution: &'a ToolExecution<'a>,
    ) -> CapabilityFuture<'a, ToolOutcome> {
        Box::pin(async move {
            let name = execution.call().name();
            let Some(tool) = self
                .client
                .tools()
                .into_iter()
                .find(|tool| namespaced(&self.client.server, &tool.name) == name)
            else {
                return Err(Error::NotFound);
            };
            self.client
                .call_tool(
                    execution.scope(),
                    &tool.name,
                    execution.call().arguments().clone(),
                )
                .await
        })
    }
}

/// The registry name for one server tool.
pub fn namespaced(server: &str, tool: &str) -> String {
    let mut name = String::with_capacity(server.len() + tool.len() + 6);
    name.push_str("mcp__");
    name.push_str(server);
    name.push_str("__");
    for character in tool.chars() {
        name.push(
            if character.is_ascii_alphanumeric() || character == '_' || character == '-' {
                character.to_ascii_lowercase()
            } else {
                '_'
            },
        );
    }
    if name.len() > 64 {
        name.truncate(64);
    }
    name
}

fn parse_tool(value: &Value) -> Option<McpTool> {
    let name = value.get("name").and_then(Value::as_str)?;
    if !valid_tool_id(name) {
        return None;
    }
    let description = bounded_text(
        value
            .get("description")
            .and_then(Value::as_str)
            .unwrap_or_default(),
        512,
    );
    let schema = value.get("inputSchema")?.clone();
    if validate_schema(&schema).is_err() {
        return None;
    }
    Some(McpTool {
        name: name.to_owned(),
        description,
        schema,
    })
}

/// MCP tool names may contain uppercase letters and dots; Termera registry names
/// may not, so a raw name is validated here and namespaced on registration.
fn valid_tool_id(name: &str) -> bool {
    !name.is_empty()
        && name.len() <= 128
        && name
            .bytes()
            .all(|byte| byte.is_ascii_alphanumeric() || matches!(byte, b'_' | b'-' | b'.'))
}

#[cfg(test)]
mod tests {
    use std::{collections::VecDeque, sync::Mutex};

    use super::*;

    #[derive(Default)]
    struct RecordingTransport {
        token: Mutex<Option<String>>,
        frames: Mutex<Vec<Value>>,
        replies: Mutex<VecDeque<Vec<u8>>>,
    }

    impl McpTransport for RecordingTransport {
        fn authenticate<'a>(&'a self, auth: &'a McpAuth) -> CapabilityFuture<'a, ()> {
            Box::pin(async move {
                *self.token.lock().unwrap() = auth.token().map(|token| token.expose().to_owned());
                Ok(())
            })
        }

        fn send<'a>(&'a self, frame: Vec<u8>) -> CapabilityFuture<'a, ()> {
            Box::pin(async move {
                let value: Value =
                    serde_json::from_slice(&frame).map_err(|_| Error::InvalidInput)?;
                self.frames.lock().unwrap().push(value.clone());
                if value.get("method").and_then(Value::as_str) == Some("initialize") {
                    let reply = json!({
                        "jsonrpc": "2.0",
                        "id": value["id"].clone(),
                        "result": {
                            "protocolVersion": PROTOCOL_VERSION,
                            "capabilities": {"tools": {}},
                            "serverInfo": {"name": "demo", "version": "1"},
                        },
                    });
                    let reply = serde_json::to_vec(&reply).map_err(|_| Error::Internal)?;
                    self.replies.lock().unwrap().push_back(reply);
                }
                Ok(())
            })
        }

        fn receive<'a>(&'a self) -> CapabilityFuture<'a, Option<Vec<u8>>> {
            Box::pin(async move { Ok(self.replies.lock().unwrap().pop_front()) })
        }
    }

    fn owner(user: u128) -> Owner {
        Owner {
            tenant_id: termera_domain::TenantId::new(1).unwrap(),
            user_id: termera_domain::UserId::new(user).unwrap(),
        }
    }

    fn client_with(transport: Arc<RecordingTransport>, auth: McpAuth) -> Arc<McpClient> {
        Arc::new(
            McpClient::new(McpClientConfig {
                owner: owner(1),
                server: "demo".to_owned(),
                transport,
                policy: McpPolicy::enabled(),
                auth,
                audit: Arc::new(AuditLog::new()),
                max_message_bytes: 4096,
            })
            .unwrap(),
        )
    }

    #[tokio::test(start_paused = true)]
    async fn queued_cancellation_and_deadline_never_write_a_request() {
        let transport = Arc::new(RecordingTransport::default());
        let client = client_with(transport.clone(), McpAuth::None);
        let guard = client.in_flight.lock().await;
        for expected in [Error::Cancelled, Error::DeadlineExceeded] {
            let scope = CallScope::with_timeout(owner(1), std::time::Duration::from_secs(5));
            let mut request = std::pin::pin!(client.request(&scope, "tools/list", None));
            tokio::select! {
                biased;
                _ = &mut request => panic!("request bypassed serialization"),
                _ = std::future::ready(()) => {}
            }
            if expected == Error::Cancelled {
                scope.cancellation().cancel();
            }
            let result = tokio::time::timeout(std::time::Duration::from_secs(6), request)
                .await
                .expect("queued request must finish while the lock is held");
            assert_eq!(result.unwrap_err(), expected);
        }
        drop(guard);
        assert!(transport.frames.lock().unwrap().is_empty());
    }

    #[tokio::test]
    async fn a_scope_from_another_owner_cannot_drive_the_client() {
        let transport = Arc::new(RecordingTransport::default());
        let client = client_with(transport.clone(), McpAuth::None);
        let scope = CallScope::with_timeout(owner(2), std::time::Duration::from_secs(5));
        assert_eq!(
            client.initialize(&scope).await.unwrap_err(),
            Error::PermissionDenied
        );
        assert!(transport.frames.lock().unwrap().is_empty());
        assert!(transport.token.lock().unwrap().is_none());
    }

    #[tokio::test]
    async fn the_credential_reaches_the_transport_before_the_handshake() {
        let transport = Arc::new(RecordingTransport::default());
        let client = client_with(
            transport.clone(),
            McpAuth::Token(SecretText::new("test-token").unwrap()),
        );
        let scope = CallScope::with_timeout(owner(1), std::time::Duration::from_secs(5));
        let info = client.initialize(&scope).await.unwrap();
        assert_eq!(info.protocol_version(), PROTOCOL_VERSION);
        assert_eq!(
            transport.token.lock().unwrap().as_deref(),
            Some("test-token")
        );
        let frames = transport.frames.lock().unwrap();
        assert_eq!(
            frames[0].get("method").and_then(Value::as_str),
            Some("initialize")
        );
        assert!(frames.iter().any(|frame| {
            frame.get("method").and_then(Value::as_str) == Some("notifications/initialized")
        }));
    }

    #[test]
    fn policies_are_disabled_by_default_and_filter_tools() {
        let policy = McpPolicy::new();
        assert!(!policy.is_enabled());
        assert!(policy.tools_allowed());
        assert!(!policy.resources_allowed());
        assert!(policy.prompts_allowed());
        let policy = McpPolicy::enabled()
            .with_allowed_tools(&["read_file", "list_dir"])
            .unwrap();
        assert!(policy.permits_tool("read_file"));
        assert!(!policy.permits_tool("write_file"));
        assert!(policy.clone().with_allowed_tools(&["bad tool"]).is_err());
        assert!(policy.clone().with_max_tools(0).is_err());
        assert!(policy.with_max_result_bytes(MAX_RESULT_BYTES + 1).is_err());
    }

    #[test]
    fn namespacing_is_lowercase_and_bounded() {
        assert_eq!(namespaced("github", "ListPRs"), "mcp__github__listprs");
        assert_eq!(namespaced("gh", "read.file"), "mcp__gh__read_file");
        let long = "x".repeat(200);
        assert_eq!(namespaced("server", &long).len(), 64);
    }

    #[test]
    fn tools_require_a_valid_schema() {
        let tool = parse_tool(&json!({
            "name": "read_file",
            "description": "Read a file",
            "inputSchema": {"type": "object", "properties": {"path": {"type": "string"}}},
        }))
        .unwrap();
        assert_eq!(tool.name(), "read_file");
        assert!(
            parse_tool(&json!({"name": "read file", "inputSchema": {"type": "object"}})).is_none()
        );
        assert!(
            parse_tool(&json!({"name": "read_file", "inputSchema": {"type": "string"}})).is_none()
        );
        assert!(parse_tool(&json!({"name": "read_file"})).is_none());
    }

    #[test]
    fn unlisted_tools_produce_no_definitions() {
        let client = test_client(McpPolicy::enabled());
        assert!(client.definitions().is_empty());
        assert!(client.auth().token().is_none());
    }

    fn test_client(policy: McpPolicy) -> Arc<McpClient> {
        let (transport, _peer) = super::super::transport::duplex_pair();
        Arc::new(
            McpClient::new(McpClientConfig {
                owner: termera_domain::Owner {
                    tenant_id: termera_domain::TenantId::new(1).unwrap(),
                    user_id: termera_domain::UserId::new(1).unwrap(),
                },
                server: "test".to_owned(),
                transport: Arc::new(transport),
                policy,
                auth: McpAuth::None,
                audit: Arc::new(AuditLog::new()),
                max_message_bytes: 4096,
            })
            .unwrap(),
        )
    }
}
