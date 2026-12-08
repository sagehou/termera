// SPDX-License-Identifier: GPL-3.0-only

//! MCP handshake, authentication, permissions, tool calls and cancellation.

use std::{
    sync::{
        Arc,
        atomic::{AtomicBool, Ordering},
    },
    time::Duration,
};

use serde_json::{Value, json};
use termera_ai::{
    AuditLog, CallScope, DispatchLimits, Dispatcher, DispatcherConfig, NoopToolSink, SecretText,
    ToolCall,
    mcp::{
        DuplexTransport, McpAuth, McpClient, McpClientConfig, McpPolicy, McpServer,
        McpServerConfig, McpServerLimits, McpTransport, PROTOCOL_VERSION, duplex_pair,
    },
    tools::{
        ApprovalPolicy, Approvals, AutoApprover, RiskClass, ScopeGrant, TargetKind, ToolDefinition,
        ToolExecution, ToolExecutor, ToolOutcome, ToolRegistry,
    },
};
use termera_domain::{CapabilityFuture, Error, Owner, SessionId, TenantId, UserId};

fn owner() -> Owner {
    Owner {
        tenant_id: TenantId::new(1).unwrap(),
        user_id: UserId::new(1).unwrap(),
    }
}

fn session() -> SessionId {
    SessionId::new(1).unwrap()
}

fn read_definition() -> ToolDefinition {
    ToolDefinition::new(
        "terminal.read",
        "Read terminal output.",
        json!({
            "type": "object",
            "properties": {"session_id": {"type": "string", "minLength": 32, "maxLength": 32}},
            "required": ["session_id"],
            "additionalProperties": false,
        }),
        RiskClass::ReadOnly,
        TargetKind::Session,
    )
    .unwrap()
}

fn send_definition() -> ToolDefinition {
    ToolDefinition::new(
        "terminal.send",
        "Send text input to a terminal session.",
        json!({
            "type": "object",
            "properties": {
                "session_id": {"type": "string", "minLength": 32, "maxLength": 32},
                "text": {"type": "string", "minLength": 1, "maxLength": 64},
            },
            "required": ["session_id", "text"],
            "additionalProperties": false,
        }),
        RiskClass::Mutating,
        TargetKind::Session,
    )
    .unwrap()
}

struct TextExecutor {
    text: String,
}

impl ToolExecutor for TextExecutor {
    fn execute<'a>(
        &'a self,
        execution: &'a ToolExecution<'a>,
    ) -> CapabilityFuture<'a, ToolOutcome> {
        Box::pin(async move {
            execution.check()?;
            Ok(ToolOutcome::success(self.text.clone()))
        })
    }
}

struct SlowExecutor {
    observed: Arc<AtomicBool>,
    started: Arc<AtomicBool>,
    iterations: usize,
}

impl ToolExecutor for SlowExecutor {
    fn execute<'a>(
        &'a self,
        execution: &'a ToolExecution<'a>,
    ) -> CapabilityFuture<'a, ToolOutcome> {
        Box::pin(async move {
            self.started.store(true, Ordering::SeqCst);
            for _ in 0..self.iterations {
                if execution.scope().cancellation().is_cancelled() {
                    self.observed.store(true, Ordering::SeqCst);
                    return Err(Error::Cancelled);
                }
                tokio::time::sleep(Duration::from_millis(5)).await;
            }
            Ok(ToolOutcome::success("finished"))
        })
    }
}

fn grants(allow_send: bool) -> ScopeGrant {
    let mut grants = ScopeGrant::new(owner());
    grants.allow_session(session()).unwrap();
    grants.allow_tool("terminal.read").unwrap();
    grants.allow_tool("terminal.slow").unwrap();
    if allow_send {
        grants.allow_tool("terminal.send").unwrap();
    }
    grants
}

fn registry(slow: Option<Arc<AtomicBool>>) -> Arc<ToolRegistry> {
    registry_with(slow, None)
}

fn registry_with(
    slow: Option<Arc<AtomicBool>>,
    started: Option<Arc<AtomicBool>>,
) -> Arc<ToolRegistry> {
    registry_with_iterations(slow, started, 300)
}

fn registry_with_iterations(
    slow: Option<Arc<AtomicBool>>,
    started: Option<Arc<AtomicBool>>,
    iterations: usize,
) -> Arc<ToolRegistry> {
    let registry = Arc::new(ToolRegistry::new());
    registry
        .register(
            read_definition(),
            Arc::new(TextExecutor {
                text: "terminal output".to_owned(),
            }),
        )
        .unwrap();
    registry
        .register(
            send_definition(),
            Arc::new(TextExecutor {
                text: "sent".to_owned(),
            }),
        )
        .unwrap();
    registry
        .register(
            ToolDefinition::new(
                "terminal.slow",
                "A slow read used for cancellation tests.",
                json!({
                    "type": "object",
                    "properties": {"session_id": {"type": "string", "minLength": 32, "maxLength": 32}},
                    "required": ["session_id"],
                    "additionalProperties": false,
                }),
                RiskClass::ReadOnly,
                TargetKind::Session,
            )
            .unwrap(),
            Arc::new(SlowExecutor {
                observed: slow.unwrap_or_default(),
                started: started.unwrap_or_default(),
                iterations,
            }),
        )
        .unwrap();
    registry
}

fn server(
    tools: Arc<ToolRegistry>,
    grants: ScopeGrant,
    policy: ApprovalPolicy,
    token: Option<&str>,
) -> Arc<McpServer> {
    Arc::new(
        McpServer::new(McpServerConfig {
            owner: owner(),
            name: "demo".to_owned(),
            version: "0.1.0".to_owned(),
            tools,
            policy,
            grants,
            approvals: Arc::new(Approvals::new()),
            audit: Arc::new(AuditLog::new()),
            approver: Arc::new(AutoApprover::approve()),
            required_token: token.map(|word| SecretText::new(word).unwrap()),
            limits: McpServerLimits::new()
                .with_request_timeout(Duration::from_secs(5))
                .unwrap(),
        })
        .unwrap(),
    )
}

fn start(
    tools: Arc<ToolRegistry>,
    grants: ScopeGrant,
    token: Option<&str>,
) -> (
    Arc<dyn McpTransport>,
    tokio::task::JoinHandle<Result<(), Error>>,
) {
    let (client_transport, server_transport) = duplex_pair();
    let server = server(tools, grants, ApprovalPolicy::trusted(), token);
    let presented = token.map(|word| SecretText::new(word).unwrap());
    let scope = CallScope::with_timeout(owner(), Duration::from_secs(20));
    let transport: Arc<dyn McpTransport> = Arc::new(server_transport);
    let task =
        tokio::spawn(async move { server.serve(transport, presented.as_ref(), &scope).await });
    let client: Arc<dyn McpTransport> = Arc::new(client_transport);
    (client, task)
}

fn make_client(transport: Arc<dyn McpTransport>, policy: McpPolicy) -> Arc<McpClient> {
    Arc::new(
        McpClient::new(McpClientConfig {
            owner: owner(),
            server: "demo".to_owned(),
            transport,
            policy,
            auth: McpAuth::None,
            audit: Arc::new(AuditLog::new()),
            max_message_bytes: 64 * 1024,
        })
        .unwrap(),
    )
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn handshake_discovery_and_tool_calls_work() {
    let tools = registry(None);
    let (transport, _server_task) = start(tools.clone(), grants(true), None);
    let client = make_client(transport, McpPolicy::enabled());

    let scope = CallScope::with_timeout(owner(), Duration::from_secs(10));
    let info = client.initialize(&scope).await.unwrap();
    assert_eq!(info.protocol_version(), PROTOCOL_VERSION);
    assert!(info.supports_tools());

    let list = client.list_tools(&scope).await.unwrap();
    assert_eq!(list.len(), 3);
    assert!(list.iter().any(|tool| tool.name() == "terminal.read"));

    let outcome = client
        .call_tool(&scope, "terminal.read", json!({"session_id": null}))
        .await;
    assert_eq!(outcome.unwrap_err(), Error::InvalidInput);

    let outcome = client
        .call_tool(
            &scope,
            "terminal.read",
            json!({"session_id": session().to_string()}),
        )
        .await
        .unwrap();
    assert!(!outcome.is_error());
    assert_eq!(outcome.text().trim(), "terminal output");

    let definitions = client.definitions();
    assert_eq!(definitions.len(), 3);
    assert!(
        definitions
            .iter()
            .any(|definition| definition.name() == "mcp__demo__terminal_read")
    );

    let registry = Arc::new(ToolRegistry::new());
    assert_eq!(client.register_into(&registry).unwrap(), 3);
    let mut dispatcher_grants = ScopeGrant::new(owner());
    dispatcher_grants
        .allow_tool("mcp__demo__terminal_read")
        .unwrap();
    let dispatcher = Dispatcher::new(DispatcherConfig {
        owner: owner(),
        conversation: None,
        registry: registry.clone(),
        policy: ApprovalPolicy::trusted(),
        grants: dispatcher_grants,
        approvals: Arc::new(Approvals::new()),
        audit: Arc::new(AuditLog::new()),
        limits: DispatchLimits::new(),
    })
    .unwrap();
    let call = ToolCall::new(
        "call_1",
        "mcp__demo__terminal_read",
        json!({"session_id": session().to_string()}),
    )
    .unwrap();
    let outcome = dispatcher
        .dispatch(&call, &scope, &AutoApprover::approve(), &mut NoopToolSink)
        .await
        .unwrap();
    assert!(outcome.text().contains("terminal output"));
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn authentication_rejects_missing_and_wrong_tokens() {
    let server = server(
        registry(None),
        grants(true),
        ApprovalPolicy::trusted(),
        Some("server-token"),
    );
    let (_client, server_transport) = duplex_pair();
    let transport: Arc<dyn McpTransport> = Arc::new(server_transport);
    let scope = CallScope::with_timeout(owner(), Duration::from_secs(5));
    assert_eq!(
        server.serve(transport, None, &scope).await.unwrap_err(),
        Error::PermissionDenied
    );

    let (_client, server_transport) = duplex_pair();
    let transport: Arc<dyn McpTransport> = Arc::new(server_transport);
    let wrong = SecretText::new("wrong-token").unwrap();
    assert_eq!(
        server
            .serve(transport, Some(&wrong), &scope)
            .await
            .unwrap_err(),
        Error::PermissionDenied
    );
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn grants_and_policy_bound_what_the_server_exposes() {
    let (transport, _server_task) = start(registry(None), grants(false), None);
    let client = make_client(transport, McpPolicy::enabled());
    let scope = CallScope::with_timeout(owner(), Duration::from_secs(10));
    client.initialize(&scope).await.unwrap();
    let list = client.list_tools(&scope).await.unwrap();
    assert!(!list.iter().any(|tool| tool.name() == "terminal.send"));
    assert!(list.iter().any(|tool| tool.name() == "terminal.read"));
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn the_server_applies_the_approval_policy_to_remote_calls() {
    let (client_transport, server_transport) = duplex_pair();
    let server = server(
        registry(None),
        grants(true),
        ApprovalPolicy::read_only(),
        None,
    );
    let scope = CallScope::with_timeout(owner(), Duration::from_secs(20));
    let transport: Arc<dyn McpTransport> = Arc::new(server_transport);
    let _task = tokio::spawn(async move { server.serve(transport, None, &scope).await });
    let client = make_client(Arc::new(client_transport), McpPolicy::enabled());
    let scope = CallScope::with_timeout(owner(), Duration::from_secs(10));
    client.initialize(&scope).await.unwrap();
    client.list_tools(&scope).await.unwrap();
    let outcome = client
        .call_tool(
            &scope,
            "terminal.send",
            json!({"session_id": session().to_string(), "text": "ls"}),
        )
        .await
        .unwrap();
    assert!(outcome.is_error());
    assert!(outcome.text().contains("read_only_mode"));
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_disabled_server_and_a_disallowed_tool_are_refused() {
    let tools = registry(None);
    let (transport, _server_task) = start(tools, grants(true), None);
    let disabled = make_client(transport, McpPolicy::new());
    let scope = CallScope::with_timeout(owner(), Duration::from_secs(5));
    assert_eq!(
        disabled.initialize(&scope).await.unwrap_err(),
        Error::PermissionDenied
    );

    let (transport, _server_task) = start(registry(None), grants(true), None);
    let client = make_client(
        transport,
        McpPolicy::enabled()
            .with_tools(false)
            .with_max_tools(4)
            .unwrap(),
    );
    client.initialize(&scope).await.unwrap();
    assert_eq!(
        client
            .call_tool(
                &scope,
                "terminal.read",
                json!({"session_id": session().to_string()}),
            )
            .await
            .unwrap_err(),
        Error::PermissionDenied
    );

    let (transport, _server_task) = start(registry(None), grants(true), None);
    let client = make_client(
        transport,
        McpPolicy::enabled()
            .with_allowed_tools(&["terminal.slow"])
            .unwrap(),
    );
    client.initialize(&scope).await.unwrap();
    client.list_tools(&scope).await.unwrap();
    assert_eq!(
        client
            .call_tool(
                &scope,
                "terminal.read",
                json!({"session_id": session().to_string()}),
            )
            .await
            .unwrap_err(),
        Error::PermissionDenied
    );
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn cancellation_reaches_the_server_and_interrupts_the_tool() {
    let observed = Arc::new(AtomicBool::new(false));
    let started = Arc::new(AtomicBool::new(false));
    // A long window keeps this test about cancellation, not about how quickly a
    // loaded CI runner schedules the server's reader task.
    let tools = registry_with_iterations(Some(observed.clone()), Some(started.clone()), 4_000);
    let (transport, _server_task) = start(tools, grants(true), None);
    let client = make_client(transport, McpPolicy::enabled());
    let scope = CallScope::with_timeout(owner(), Duration::from_secs(10));
    client.initialize(&scope).await.unwrap();
    client.list_tools(&scope).await.unwrap();

    let cancellation = scope.cancellation().clone();
    let cancel = tokio::spawn(async move {
        for _ in 0..200 {
            if started.load(Ordering::SeqCst) {
                break;
            }
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
        cancellation.cancel();
    });
    let result = client
        .call_tool(
            &scope,
            "terminal.slow",
            json!({"session_id": session().to_string()}),
        )
        .await;
    assert_eq!(result.unwrap_err(), Error::Cancelled);
    cancel.await.unwrap();

    for _ in 0..120 {
        if observed.load(Ordering::SeqCst) {
            break;
        }
        tokio::time::sleep(Duration::from_millis(50)).await;
    }
    assert!(observed.load(Ordering::SeqCst));
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn advertised_schemas_are_validated_before_a_call() {
    let registry = Arc::new(ToolRegistry::new());
    registry
        .register(
            read_definition(),
            Arc::new(TextExecutor {
                text: "terminal output".to_owned(),
            }),
        )
        .unwrap();
    let (transport, _server_task) = start(registry, grants(true), None);
    let client = make_client(transport, McpPolicy::enabled());
    let scope = CallScope::with_timeout(owner(), Duration::from_secs(10));
    client.initialize(&scope).await.unwrap();
    let tools = client.list_tools(&scope).await.unwrap();
    assert_eq!(tools.len(), 1);
    assert_eq!(tools[0].name(), "terminal.read");
    assert_eq!(
        client
            .call_tool(&scope, "terminal.read", json!({"session_id": 1}))
            .await
            .unwrap_err(),
        Error::InvalidInput
    );
}

fn server_with_limits(
    tools: Arc<ToolRegistry>,
    grants: ScopeGrant,
    limits: McpServerLimits,
) -> Arc<McpServer> {
    Arc::new(
        McpServer::new(McpServerConfig {
            owner: owner(),
            name: "demo".to_owned(),
            version: "0.1.0".to_owned(),
            tools,
            policy: ApprovalPolicy::trusted(),
            grants,
            approvals: Arc::new(Approvals::new()),
            audit: Arc::new(AuditLog::new()),
            approver: Arc::new(AutoApprover::approve()),
            required_token: None,
            limits,
        })
        .unwrap(),
    )
}

fn request_frame(value: Value) -> Vec<u8> {
    serde_json::to_vec(&value).unwrap()
}

async fn receive_value(client: &DuplexTransport) -> Value {
    let frame = tokio::time::timeout(Duration::from_secs(15), client.receive_frame())
        .await
        .expect("a response frame")
        .expect("a readable frame")
        .expect("an open connection");
    serde_json::from_slice(&frame).unwrap()
}

fn initialize_frame() -> Value {
    json!({
        "jsonrpc": "2.0",
        "id": 1,
        "method": "initialize",
        "params": {
            "protocolVersion": PROTOCOL_VERSION,
            "capabilities": {},
            "clientInfo": {"name": "test", "version": "1"},
        },
    })
}

fn slow_call_frame(id: u64) -> Value {
    json!({
        "jsonrpc": "2.0",
        "id": id,
        "method": "tools/call",
        "params": {
            "name": "terminal.slow",
            "arguments": {"session_id": session().to_string()},
        },
    })
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn the_server_bounds_pending_requests() {
    let (client_transport, server_transport) = duplex_pair();
    let server = server_with_limits(
        registry(None),
        grants(true),
        McpServerLimits::new().with_max_pending(1).unwrap(),
    );
    let scope = CallScope::with_timeout(owner(), Duration::from_secs(15));
    let transport: Arc<dyn McpTransport> = Arc::new(server_transport);
    let task = tokio::spawn(async move { server.serve(transport, None, &scope).await });

    client_transport
        .send_frame(&request_frame(initialize_frame()))
        .await
        .unwrap();
    assert_eq!(receive_value(&client_transport).await["id"], json!(1));
    client_transport
        .send_frame(&request_frame(slow_call_frame(2)))
        .await
        .unwrap();
    client_transport
        .send_frame(&request_frame(slow_call_frame(3)))
        .await
        .unwrap();

    let first = receive_value(&client_transport).await;
    let second = receive_value(&client_transport).await;
    assert!(
        [first, second]
            .iter()
            .any(|value| value["error"]["message"] == "too many pending requests")
    );
    drop(client_transport);
    let _ = tokio::time::timeout(Duration::from_secs(3), task).await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn closing_the_connection_cancels_an_in_flight_tool() {
    let observed = Arc::new(AtomicBool::new(false));
    let (client_transport, server_transport) = duplex_pair();
    let server = server_with_limits(
        registry(Some(observed.clone())),
        grants(true),
        McpServerLimits::new(),
    );
    let scope = CallScope::with_timeout(owner(), Duration::from_secs(15));
    let transport: Arc<dyn McpTransport> = Arc::new(server_transport);
    let task = tokio::spawn(async move { server.serve(transport, None, &scope).await });

    client_transport
        .send_frame(&request_frame(initialize_frame()))
        .await
        .unwrap();
    assert_eq!(receive_value(&client_transport).await["id"], json!(1));
    client_transport
        .send_frame(&request_frame(slow_call_frame(2)))
        .await
        .unwrap();
    tokio::time::sleep(Duration::from_millis(150)).await;
    drop(client_transport);

    let result = tokio::time::timeout(Duration::from_secs(3), task)
        .await
        .expect("the server closes promptly")
        .expect("the server task joins");
    assert_eq!(result, Ok(()));
    for _ in 0..40 {
        if observed.load(Ordering::SeqCst) {
            break;
        }
        tokio::time::sleep(Duration::from_millis(50)).await;
    }
    assert!(observed.load(Ordering::SeqCst));
}
