// SPDX-License-Identifier: GPL-3.0-only

//! MCP handshake, authentication, permissions, tool calls and cancellation.

use std::{sync::Arc, time::Duration};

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
use tokio::sync::mpsc;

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

#[derive(Debug, Eq, PartialEq)]
enum Event {
    Started,
    Dropped { cancelled: bool },
}

struct SlowExecutor(Option<mpsc::Sender<Event>>);

struct Running<'a> {
    events: &'a mpsc::Sender<Event>,
    scope: &'a CallScope,
}

impl Drop for Running<'_> {
    fn drop(&mut self) {
        let _ = self.events.try_send(Event::Dropped {
            cancelled: self.scope.cancellation().is_cancelled(),
        });
    }
}

impl ToolExecutor for SlowExecutor {
    fn execute<'a>(
        &'a self,
        execution: &'a ToolExecution<'a>,
    ) -> CapabilityFuture<'a, ToolOutcome> {
        Box::pin(async move {
            let events = self.0.as_ref().expect("unexpected slow call");
            let _running = Running {
                events,
                scope: execution.scope(),
            };
            events.try_send(Event::Started).unwrap();
            // Force the dispatcher to interrupt a suspended future. It cannot
            // rely on another poll of the executor to report cancellation.
            std::future::pending().await
        })
    }
}

async fn event(events: &mut mpsc::Receiver<Event>) -> Event {
    tokio::time::timeout(Duration::from_secs(2), events.recv())
        .await
        .expect("executor event deadline")
        .expect("executor event channel closed")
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

fn registry(events: Option<mpsc::Sender<Event>>) -> Arc<ToolRegistry> {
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
            Arc::new(SlowExecutor(events)),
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

#[tokio::test(start_paused = true)]
async fn cancellation_while_waiting_for_consent_releases_the_plan() {
    use termera_ai::tools::{ApprovalDecision, ApprovalRequest, Approver};

    struct Waiting;
    impl Approver for Waiting {
        fn decide<'a>(
            &'a self,
            _request: &'a ApprovalRequest,
        ) -> CapabilityFuture<'a, ApprovalDecision> {
            Box::pin(std::future::pending())
        }
    }

    let approvals = Arc::new(Approvals::new());
    let dispatcher = Dispatcher::new(DispatcherConfig {
        owner: owner(),
        conversation: None,
        registry: registry(None),
        policy: ApprovalPolicy::ask(),
        grants: grants(true),
        approvals: approvals.clone(),
        audit: Arc::new(AuditLog::new()),
        limits: DispatchLimits::new(),
    })
    .unwrap();
    let call = ToolCall::new(
        "call_1",
        "terminal.send",
        json!({"session_id": session().to_string(), "text": "echo"}),
    )
    .unwrap();
    let scope = CallScope::with_timeout(owner(), Duration::from_secs(5));
    let mut sink = NoopToolSink;
    let mut work = std::pin::pin!(dispatcher.dispatch(&call, &scope, &Waiting, &mut sink));
    tokio::select! {
        biased;
        _ = &mut work => panic!("call completed without consent"),
        _ = std::future::ready(()) => {}
    }
    assert_eq!(approvals.pending(owner()).len(), 1);
    scope.cancellation().cancel();
    let result = tokio::time::timeout(Duration::from_secs(1), work).await;
    assert_eq!(result.unwrap().unwrap_err(), Error::Cancelled);
    assert!(approvals.pending(owner()).is_empty());
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn cancellation_reaches_the_server_and_interrupts_the_tool() {
    // Independent connections reuse the same request IDs under contention.
    tokio::join!(cancel_and_read(), cancel_and_read(), cancel_and_read());
}

async fn cancel_and_read() {
    let (tx, mut events) = mpsc::channel(2);
    let (transport, server_task) = start(registry(Some(tx)), grants(true), None);
    let client = make_client(transport, McpPolicy::enabled());
    let scope = CallScope::with_timeout(owner(), Duration::from_secs(10));
    client.initialize(&scope).await.unwrap();
    client.list_tools(&scope).await.unwrap();

    let args = json!({"session_id": session().to_string()});
    for _ in 0..16 {
        let call = CallScope::with_timeout(owner(), Duration::from_secs(5));
        let cancel = async {
            assert_eq!(event(&mut events).await, Event::Started);
            call.cancellation().cancel();
        };
        let slow = client.call_tool(&call, "terminal.slow", args.clone());
        let (result, ()) = tokio::join!(slow, cancel);
        assert_eq!(result.unwrap_err(), Error::Cancelled);
        assert_eq!(event(&mut events).await, Event::Dropped { cancelled: true });

        // The previous cancellation response may still be in the stream.
        let next = client
            .call_tool(&scope, "terminal.read", args.clone())
            .await
            .unwrap();
        assert_eq!(next.text().trim(), "terminal output");
    }
    drop(client);
    assert_eq!(server_task.await.unwrap(), Ok(()));
    assert_eq!(events.recv().await, None);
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

#[tokio::test(start_paused = true)]
async fn server_deadline_drops_the_executor_without_a_client_cancel() {
    let (tx, mut events) = mpsc::channel(2);
    let (client, transport) = duplex_pair();
    let limits = McpServerLimits::new()
        .with_request_timeout(Duration::from_secs(1))
        .unwrap();
    let server = server_with_limits(registry(Some(tx)), grants(true), limits);
    let scope = CallScope::with_timeout(owner(), Duration::from_secs(15));
    let task = tokio::spawn(async move { server.serve(Arc::new(transport), None, &scope).await });
    client
        .send_frame(&request_frame(initialize_frame()))
        .await
        .unwrap();
    assert_eq!(receive_value(&client).await["id"], 1);
    client
        .send_frame(&request_frame(slow_call_frame(2)))
        .await
        .unwrap();
    assert_eq!(event(&mut events).await, Event::Started);
    tokio::time::advance(Duration::from_secs(2)).await;
    assert_eq!(
        event(&mut events).await,
        Event::Dropped { cancelled: false }
    );
    let response = receive_value(&client).await;
    assert_eq!(response["id"], 2);
    assert_eq!(response["error"]["code"], -32800);
    assert_eq!(response["error"]["message"], "request deadline exceeded");
    drop(client);
    assert_eq!(task.await.unwrap(), Ok(()));
}

#[tokio::test]
async fn the_server_bounds_pending_requests() {
    let (tx, mut events) = mpsc::channel(2);
    let (client, transport) = duplex_pair();
    let server = server_with_limits(
        registry(Some(tx)),
        grants(true),
        McpServerLimits::new().with_max_pending(1).unwrap(),
    );
    let scope = CallScope::with_timeout(owner(), Duration::from_secs(15));
    let task = tokio::spawn(async move { server.serve(Arc::new(transport), None, &scope).await });

    client
        .send_frame(&request_frame(initialize_frame()))
        .await
        .unwrap();
    assert_eq!(receive_value(&client).await["id"], 1);
    client
        .send_frame(&request_frame(slow_call_frame(2)))
        .await
        .unwrap();
    assert_eq!(event(&mut events).await, Event::Started);
    client
        .send_frame(&request_frame(slow_call_frame(3)))
        .await
        .unwrap();
    let busy = receive_value(&client).await;
    assert_eq!(busy["id"], 3);
    assert_eq!(busy["error"]["message"], "too many pending requests");

    let cancel = json!({
        "jsonrpc": "2.0",
        "method": "notifications/cancelled",
        "params": {"requestId": 2},
    });
    client.send_frame(&request_frame(cancel)).await.unwrap();
    assert_eq!(event(&mut events).await, Event::Dropped { cancelled: true });
    let response = receive_value(&client).await;
    assert_eq!(response["id"], 2);
    assert_eq!(response["error"]["code"], -32800);

    let list = json!({"jsonrpc": "2.0", "method": "tools/list", "id": 4});
    client.send_frame(&request_frame(list)).await.unwrap();
    let response = receive_value(&client).await;
    assert_eq!(response["id"], 4);
    assert!(response["result"]["tools"].is_array());
    drop(client);
    assert_eq!(task.await.unwrap(), Ok(()));
    assert_eq!(events.recv().await, None);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn closing_the_connection_cancels_an_in_flight_tool() {
    let (tx, mut events) = mpsc::channel(2);
    let (transport, task) = start(registry(Some(tx)), grants(true), None);
    transport
        .send(request_frame(initialize_frame()))
        .await
        .unwrap();
    transport.receive().await.unwrap().unwrap();
    transport
        .send(request_frame(slow_call_frame(2)))
        .await
        .unwrap();
    assert_eq!(event(&mut events).await, Event::Started);
    drop(transport);

    let result = tokio::time::timeout(Duration::from_secs(3), task)
        .await
        .expect("the server closes promptly")
        .expect("the server task joins");
    assert_eq!(result, Ok(()));
    assert_eq!(event(&mut events).await, Event::Dropped { cancelled: true });
    assert_eq!(events.recv().await, None);
}
