// SPDX-License-Identifier: GPL-3.0-only

//! The MCP server: authenticated connections, bounded requests and the same
//! tool policy the in-process agent uses.
//!
//! Requests run concurrently so `notifications/cancelled` can interrupt an
//! in-flight call. Every call is dispatched through the shared policy, scope,
//! approval and audit path.

use std::{
    collections::HashMap,
    sync::{
        Arc, Mutex,
        atomic::{AtomicBool, AtomicU64, Ordering},
    },
    time::{Duration, Instant},
};

use serde_json::{Value, json};
use termera_domain::{Error, Owner};

use super::{
    jsonrpc::{
        INTERNAL_ERROR, INVALID_PARAMS, INVALID_REQUEST, JsonRpcError, JsonRpcFrame, JsonRpcId,
        JsonRpcRequest, JsonRpcResponse, METHOD_NOT_FOUND, REQUEST_CANCELLED, UNAUTHORIZED,
        parse_bytes,
    },
    transport::{MAX_FRAME_BYTES, McpTransport},
};
use crate::{
    audit::{AuditCategory, AuditLog},
    bounded::bounded_text,
    context::ToolCall,
    dispatch::{DispatchLimits, Dispatcher, DispatcherConfig, NoopToolSink},
    runtime::{CallScope, Cancellation},
    secret::SecretText,
    sync::lock,
    tools::{ApprovalPolicy, Approvals, Approver, ScopeGrant, ToolDefinition, ToolRegistry},
};

/// Server name reported during the handshake.
pub const SERVER_NAME: &str = "termera";
/// Server version reported during the handshake.
pub const SERVER_VERSION: &str = env!("CARGO_PKG_VERSION");
/// Most requests this server handles at once.
pub const MAX_PENDING_REQUESTS: usize = 8;
/// Default time one request may run.
pub const DEFAULT_REQUEST_TIMEOUT: Duration = Duration::from_secs(60);
/// Most tools listed to one client.
pub const MAX_LISTED_TOOLS: usize = 64;
const CANCEL_POLL_INTERVAL: Duration = Duration::from_millis(100);

/// Limits for one server connection.
#[derive(Clone, Copy, Debug)]
pub struct McpServerLimits {
    max_pending: usize,
    request_timeout: Duration,
    max_message_bytes: usize,
    max_result_bytes: usize,
}

impl McpServerLimits {
    pub const fn new() -> Self {
        Self {
            max_pending: MAX_PENDING_REQUESTS,
            request_timeout: DEFAULT_REQUEST_TIMEOUT,
            max_message_bytes: MAX_FRAME_BYTES,
            max_result_bytes: crate::dispatch::MAX_TOOL_OUTPUT_CHARS,
        }
    }

    pub fn with_max_pending(mut self, max: usize) -> Result<Self, Error> {
        if max == 0 || max > 64 {
            return Err(Error::InvalidInput);
        }
        self.max_pending = max;
        Ok(self)
    }

    pub fn with_request_timeout(mut self, timeout: Duration) -> Result<Self, Error> {
        if timeout.is_zero() || timeout > Duration::from_secs(600) {
            return Err(Error::InvalidInput);
        }
        self.request_timeout = timeout;
        Ok(self)
    }

    pub fn with_max_message_bytes(mut self, bytes: usize) -> Result<Self, Error> {
        if !(1024..=MAX_FRAME_BYTES).contains(&bytes) {
            return Err(Error::InvalidInput);
        }
        self.max_message_bytes = bytes;
        Ok(self)
    }

    pub fn with_max_result_bytes(mut self, bytes: usize) -> Result<Self, Error> {
        if bytes == 0 || bytes > crate::dispatch::MAX_TOOL_OUTPUT_CHARS {
            return Err(Error::InvalidInput);
        }
        self.max_result_bytes = bytes;
        Ok(self)
    }

    pub const fn max_pending(self) -> usize {
        self.max_pending
    }

    pub const fn request_timeout(self) -> Duration {
        self.request_timeout
    }

    pub const fn max_message_bytes(self) -> usize {
        self.max_message_bytes
    }

    pub const fn max_result_bytes(self) -> usize {
        self.max_result_bytes
    }
}

impl Default for McpServerLimits {
    fn default() -> Self {
        Self::new()
    }
}

/// The configuration of one MCP server.
pub struct McpServerConfig {
    pub owner: Owner,
    pub name: String,
    pub version: String,
    pub tools: Arc<ToolRegistry>,
    pub policy: ApprovalPolicy,
    pub grants: ScopeGrant,
    pub approvals: Arc<Approvals>,
    pub audit: Arc<AuditLog>,
    pub approver: Arc<dyn Approver>,
    pub required_token: Option<SecretText>,
    pub limits: McpServerLimits,
}

struct ServerState {
    initialized: AtomicBool,
    closed: AtomicBool,
    next_call: AtomicU64,
    pending: Mutex<HashMap<JsonRpcId, Cancellation>>,
}

/// The result of trying to admit one concurrent request.
enum Admission {
    Accepted,
    Busy,
    Duplicate,
}

impl ServerState {
    fn admit(&self, id: JsonRpcId, cancellation: Cancellation, max_pending: usize) -> Admission {
        let mut pending = lock(&self.pending);
        if pending.contains_key(&id) {
            return Admission::Duplicate;
        }
        if pending.len() >= max_pending {
            return Admission::Busy;
        }
        let _ = pending.insert(id, cancellation);
        Admission::Accepted
    }
}

/// One owner-scoped MCP server.
pub struct McpServer {
    owner: Owner,
    name: String,
    version: String,
    tools: Arc<ToolRegistry>,
    policy: ApprovalPolicy,
    grants: ScopeGrant,
    approvals: Arc<Approvals>,
    audit: Arc<AuditLog>,
    approver: Arc<dyn Approver>,
    required_token: Option<SecretText>,
    limits: McpServerLimits,
}

impl McpServer {
    pub fn new(config: McpServerConfig) -> Result<Self, Error> {
        if config.grants.owner() != config.owner {
            return Err(Error::PermissionDenied);
        }
        let name = bounded_text(&config.name, 64);
        let version = bounded_text(&config.version, 32);
        if name.trim().is_empty() || version.trim().is_empty() {
            return Err(Error::InvalidInput);
        }
        Ok(Self {
            owner: config.owner,
            name,
            version,
            tools: config.tools,
            policy: config.policy,
            grants: config.grants,
            approvals: config.approvals,
            audit: config.audit,
            approver: config.approver,
            required_token: config.required_token,
            limits: config.limits,
        })
    }

    pub fn name(&self) -> &str {
        &self.name
    }

    /// Serve one connection until the peer closes it or the scope is cancelled.
    ///
    /// `presented` is the credential the transport established out of band: a
    /// launch token for stdio or an authorization header for HTTP.
    pub async fn serve(
        self: &Arc<Self>,
        transport: Arc<dyn McpTransport>,
        presented: Option<&SecretText>,
        scope: &CallScope,
    ) -> Result<(), Error> {
        scope.check()?;
        if scope.owner() != self.owner {
            return Err(Error::PermissionDenied);
        }
        if let Some(required) = &self.required_token
            && !tokens_match(required, presented)
        {
            self.audit.record(
                self.owner,
                AuditCategory::Mcp,
                "mcp.auth",
                "denied",
                Some(&self.name),
            );
            return Err(Error::PermissionDenied);
        }
        self.audit.record(
            self.owner,
            AuditCategory::Mcp,
            "mcp.serve",
            "started",
            Some(&self.name),
        );
        let state = Arc::new(ServerState {
            initialized: AtomicBool::new(false),
            closed: AtomicBool::new(false),
            next_call: AtomicU64::new(0),
            pending: Mutex::new(HashMap::new()),
        });
        let result = self.serve_frames(&state, &transport, scope).await;
        state.closed.store(true, Ordering::Release);
        let pending: Vec<Cancellation> = lock(&state.pending)
            .drain()
            .map(|(_, cancellation)| cancellation)
            .collect();
        for cancellation in pending {
            cancellation.cancel();
        }
        self.audit.record(
            self.owner,
            AuditCategory::Mcp,
            "mcp.serve",
            "closed",
            Some(&self.name),
        );
        result
    }

    async fn serve_frames(
        self: &Arc<Self>,
        state: &Arc<ServerState>,
        transport: &Arc<dyn McpTransport>,
        scope: &CallScope,
    ) -> Result<(), Error> {
        loop {
            scope.check()?;
            let frame = match self.receive(transport, scope).await? {
                Some(frame) => frame,
                None => break,
            };
            match frame {
                JsonRpcFrame::Request(request) => {
                    let cancellation = Cancellation::new();
                    let admission = state.admit(
                        request.id().clone(),
                        cancellation.clone(),
                        self.limits.max_pending,
                    );
                    match admission {
                        Admission::Duplicate => {
                            let response = JsonRpcResponse::failure(
                                request.id().clone(),
                                JsonRpcError::new(INVALID_REQUEST, "duplicate request id"),
                            );
                            self.send(transport, &response.to_value()).await?;
                            continue;
                        }
                        Admission::Busy => {
                            let response = JsonRpcResponse::failure(
                                request.id().clone(),
                                JsonRpcError::new(INTERNAL_ERROR, "too many pending requests"),
                            );
                            self.send(transport, &response.to_value()).await?;
                            continue;
                        }
                        Admission::Accepted => {}
                    }
                    let server = Arc::clone(self);
                    let transport = Arc::clone(transport);
                    let state = Arc::clone(state);
                    let deadline = Instant::now() + self.limits.request_timeout;
                    tokio::spawn(async move {
                        if state.closed.load(Ordering::Acquire) {
                            let _ = lock(&state.pending).remove(request.id());
                            return;
                        }
                        let id = request.id().clone();
                        let response = server
                            .handle_request(&state, request, cancellation, deadline)
                            .await;
                        if !state.closed.load(Ordering::Acquire) {
                            let _ = server.send(&transport, &response.to_value()).await;
                        }
                        let _ = lock(&state.pending).remove(&id);
                    });
                }
                JsonRpcFrame::Notification(notification) => {
                    eprintln!("mcp debug: server notification {}", notification.method());
                    if notification.method() == "notifications/cancelled" {
                        let id = notification
                            .params()
                            .and_then(|params| params.get("requestId"))
                            .and_then(JsonRpcId::from_value);
                        let found = id
                            .as_ref()
                            .and_then(|id| lock(&state.pending).get(id).cloned());
                        eprintln!("mcp debug: cancel id={id:?} found={}", found.is_some());
                        if let Some(cancellation) = found {
                            cancellation.cancel();
                        }
                    }
                }
                JsonRpcFrame::Response(_) => {}
            }
        }
        Ok(())
    }

    async fn handle_request(
        &self,
        state: &Arc<ServerState>,
        request: JsonRpcRequest,
        cancellation: Cancellation,
        deadline: Instant,
    ) -> JsonRpcResponse {
        let id = request.id().clone();
        let method = request.method();
        self.audit.record(
            self.owner,
            AuditCategory::Mcp,
            "mcp.request",
            "started",
            Some(method),
        );
        match method {
            "initialize" => {
                state.initialized.store(true, Ordering::Release);
                JsonRpcResponse::success(
                    id,
                    json!({
                        "protocolVersion": super::PROTOCOL_VERSION,
                        "capabilities": {
                            "tools": {"listChanged": false},
                            "resources": {"subscribe": false},
                            "prompts": {"listChanged": false},
                        },
                        "serverInfo": {"name": &self.name, "version": &self.version},
                    }),
                )
            }
            "ping" => JsonRpcResponse::success(id, json!({})),
            _ if !state.initialized.load(Ordering::Acquire) => JsonRpcResponse::failure(
                id,
                JsonRpcError::new(INVALID_REQUEST, "initialize is required first"),
            ),
            "tools/list" => self.list_tools(id),
            "tools/call" => {
                self.call_tool(state, id, request.params(), cancellation, deadline)
                    .await
            }
            "resources/list" => JsonRpcResponse::success(id, json!({"resources": []})),
            "prompts/list" => JsonRpcResponse::success(id, json!({"prompts": []})),
            _ => {
                JsonRpcResponse::failure(id, JsonRpcError::new(METHOD_NOT_FOUND, "unknown method"))
            }
        }
    }

    fn list_tools(&self, id: JsonRpcId) -> JsonRpcResponse {
        let tools: Vec<Value> = self
            .tools
            .definitions()
            .into_iter()
            .filter(|definition| self.grants.permits_tool(definition.name()).is_ok())
            .take(MAX_LISTED_TOOLS)
            .map(tool_value)
            .collect();
        JsonRpcResponse::success(id, json!({"tools": tools}))
    }

    async fn call_tool(
        &self,
        state: &Arc<ServerState>,
        id: JsonRpcId,
        params: Option<&Value>,
        cancellation: Cancellation,
        deadline: Instant,
    ) -> JsonRpcResponse {
        let Some(params) = params else {
            return JsonRpcResponse::failure(
                id,
                JsonRpcError::new(INVALID_PARAMS, "tools/call needs params"),
            );
        };
        let Some(name) = params.get("name").and_then(Value::as_str) else {
            return JsonRpcResponse::failure(
                id,
                JsonRpcError::new(INVALID_PARAMS, "tools/call needs a tool name"),
            );
        };
        let arguments = params
            .get("arguments")
            .cloned()
            .unwrap_or_else(|| Value::Object(serde_json::Map::new()));
        if self.tools.definition(name).is_none() {
            return JsonRpcResponse::failure(id, JsonRpcError::new(INVALID_PARAMS, "unknown tool"));
        }
        let call_id = format!(
            "mcp_{}",
            state
                .next_call
                .fetch_add(1, Ordering::AcqRel)
                .saturating_add(1)
        );
        let call = match ToolCall::new(call_id, name, arguments) {
            Ok(call) => call,
            Err(error) => {
                return JsonRpcResponse::failure(
                    id,
                    JsonRpcError::new(INVALID_PARAMS, error.code()),
                );
            }
        };
        let dispatcher = match Dispatcher::new(DispatcherConfig {
            owner: self.owner,
            conversation: None,
            registry: self.tools.clone(),
            policy: self.policy.clone(),
            grants: self.grants.clone(),
            approvals: self.approvals.clone(),
            audit: self.audit.clone(),
            limits: DispatchLimits::new().with_max_output_chars(self.limits.max_result_bytes),
        }) {
            Ok(dispatcher) => dispatcher,
            Err(error) => {
                return JsonRpcResponse::failure(
                    id,
                    JsonRpcError::new(INTERNAL_ERROR, error.code()),
                );
            }
        };
        let scope = CallScope::new(self.owner, deadline, cancellation);
        let mut sink = NoopToolSink;
        match dispatcher
            .dispatch(&call, &scope, self.approver.as_ref(), &mut sink)
            .await
        {
            Ok(outcome) => {
                self.audit.record(
                    self.owner,
                    AuditCategory::Mcp,
                    "mcp.call",
                    if outcome.is_error() { "error" } else { "ok" },
                    Some(name),
                );
                JsonRpcResponse::success(
                    id,
                    json!({
                        "content": [{"type": "text", "text": outcome.text()}],
                        "isError": outcome.is_error(),
                    }),
                )
            }
            Err(Error::Cancelled) => JsonRpcResponse::failure(
                id,
                JsonRpcError::new(REQUEST_CANCELLED, "request cancelled by the client"),
            ),
            Err(Error::DeadlineExceeded) => JsonRpcResponse::failure(
                id,
                JsonRpcError::new(REQUEST_CANCELLED, "request deadline exceeded"),
            ),
            Err(Error::PermissionDenied) => {
                JsonRpcResponse::failure(id, JsonRpcError::new(UNAUTHORIZED, "permission denied"))
            }
            Err(error) => {
                JsonRpcResponse::failure(id, JsonRpcError::new(INTERNAL_ERROR, error.code()))
            }
        }
    }

    async fn receive(
        &self,
        transport: &Arc<dyn McpTransport>,
        scope: &CallScope,
    ) -> Result<Option<JsonRpcFrame>, Error> {
        let mut next = Box::pin(transport.receive());
        let mut tick = tokio::time::interval(CANCEL_POLL_INTERVAL);
        loop {
            tokio::select! {
                result = &mut next => {
                    let Some(bytes) = result? else { return Ok(None) };
                    return parse_bytes(&bytes, self.limits.max_message_bytes)
                        .map(Some)
                        .map_err(|error| error.domain_error());
                }
                _ = tick.tick() => scope.check()?,
            }
        }
    }

    async fn send(&self, transport: &Arc<dyn McpTransport>, value: &Value) -> Result<(), Error> {
        let encoded = serde_json::to_vec(value).map_err(|_| Error::Internal)?;
        if encoded.len() > self.limits.max_message_bytes {
            return Err(Error::ResourceExhausted);
        }
        transport.send(encoded).await
    }
}

fn tool_value(definition: ToolDefinition) -> Value {
    json!({
        "name": definition.name(),
        "description": definition.description(),
        "inputSchema": definition.schema(),
    })
}

fn tokens_match(expected: &SecretText, presented: Option<&SecretText>) -> bool {
    let Some(presented) = presented else {
        return false;
    };
    let expected = expected.expose().as_bytes();
    let presented = presented.expose().as_bytes();
    if expected.len() != presented.len() {
        return false;
    }
    let mut difference = 0_u8;
    for (left, right) in expected.iter().zip(presented) {
        difference |= left ^ right;
    }
    difference == 0
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn tokens_match_exactly_and_without_early_exit() {
        let expected = SecretText::new("token-value").unwrap();
        assert!(tokens_match(&expected, Some(&expected)));
        let wrong = SecretText::new("token-valuf").unwrap();
        assert!(!tokens_match(&expected, Some(&wrong)));
        assert!(!tokens_match(&expected, None));
        let short = SecretText::new("short").unwrap();
        assert!(!tokens_match(&expected, Some(&short)));
    }

    #[test]
    fn limits_are_bounded() {
        assert!(McpServerLimits::new().with_max_pending(0).is_err());
        assert!(McpServerLimits::new().with_max_pending(65).is_err());
        assert!(
            McpServerLimits::new()
                .with_request_timeout(Duration::ZERO)
                .is_err()
        );
        assert!(McpServerLimits::new().with_max_message_bytes(1).is_err());
        assert!(McpServerLimits::new().with_max_result_bytes(0).is_err());
        assert_eq!(McpServerLimits::new().max_pending(), MAX_PENDING_REQUESTS);
    }
}
