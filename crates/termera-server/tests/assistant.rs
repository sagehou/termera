// SPDX-License-Identifier: GPL-3.0-only

//! The server assistant entry: provider, Skills, approval and MCP path.

use std::{
    collections::VecDeque,
    sync::{
        Arc, Mutex,
        atomic::{AtomicU64, Ordering},
    },
    time::Duration,
};

use serde_json::{Value, json};
use termera_ai::{
    AuditLog, CallScope, SecretText, Skill,
    mcp::{
        McpAuth, McpClient, McpClientConfig, McpPolicy, McpServer, McpServerConfig,
        McpServerLimits, McpTransport, duplex_pair,
    },
    provider::{
        ModelBody, ModelRequest, ModelResponse, ModelTransport, ProviderKind, ProviderProfile,
    },
    tools::{
        ApprovalDecision, ApprovalPolicy, Approvals, AutoApprover, RiskClass, ScopeGrant,
        TargetKind, ToolDefinition, ToolExecution, ToolExecutor, ToolOutcome,
    },
};
use termera_core::domain::{CapabilityFuture, Error, Owner, SessionId, TenantId, UserId};
use termera_server::assistant::{Assistant, AssistantConfig, AssistantEventKind, RunRequest};

fn owner() -> Owner {
    Owner {
        tenant_id: TenantId::new(1).unwrap(),
        user_id: UserId::new(1).unwrap(),
    }
}

fn other_owner() -> Owner {
    Owner {
        tenant_id: TenantId::new(1).unwrap(),
        user_id: UserId::new(2).unwrap(),
    }
}

fn session() -> SessionId {
    SessionId::new(1).unwrap()
}

struct ScriptedBody {
    chunks: VecDeque<Vec<u8>>,
}

impl ModelBody for ScriptedBody {
    fn next_chunk<'a>(&'a mut self) -> CapabilityFuture<'a, Option<Vec<u8>>> {
        Box::pin(async move { Ok(self.chunks.pop_front()) })
    }
}

struct ScriptedTransport {
    responses: Mutex<VecDeque<Vec<u8>>>,
    requests: Mutex<Vec<Value>>,
}

impl ScriptedTransport {
    fn new(responses: Vec<Vec<u8>>) -> Self {
        Self {
            responses: Mutex::new(responses.into()),
            requests: Mutex::new(Vec::new()),
        }
    }

    fn requests(&self) -> Vec<Value> {
        self.requests.lock().unwrap().clone()
    }
}

impl ModelTransport for ScriptedTransport {
    fn send<'a>(
        &'a self,
        request: ModelRequest,
        _scope: &'a CallScope,
    ) -> CapabilityFuture<'a, ModelResponse> {
        Box::pin(async move {
            self.requests
                .lock()
                .unwrap()
                .push(serde_json::from_slice(request.body()).unwrap());
            let chunks = self
                .responses
                .lock()
                .unwrap()
                .pop_front()
                .ok_or(Error::Unavailable)?;
            Ok(ModelResponse::new(
                200,
                Some("text/event-stream".to_owned()),
                Box::new(ScriptedBody {
                    chunks: chunks
                        .split(|byte| *byte == b'\n')
                        .filter(|line| !line.is_empty())
                        .map(|line| {
                            let mut frame = line.to_vec();
                            frame.extend_from_slice(b"\n\n");
                            frame
                        })
                        .collect(),
                }),
            ))
        })
    }
}

fn sse(chunks: Vec<Value>) -> Vec<u8> {
    let mut bytes = Vec::new();
    for chunk in chunks {
        bytes.extend_from_slice(b"data: ");
        bytes.extend_from_slice(chunk.to_string().as_bytes());
        bytes.extend_from_slice(b"\n\n");
    }
    bytes.extend_from_slice(b"data: [DONE]\n\n");
    bytes
}

fn text_turn(text: &str) -> Vec<u8> {
    sse(vec![
        json!({"choices": [{"delta": {"content": text}, "finish_reason": "stop"}]}),
    ])
}

fn tool_turn(name: &str, arguments: &Value) -> Vec<u8> {
    sse(vec![json!({
        "choices": [{
            "delta": {
                "tool_calls": [{
                    "index": 0,
                    "id": "call_1",
                    "function": {"name": name, "arguments": arguments.to_string()},
                }],
            },
            "finish_reason": "tool_calls",
        }],
    })])
}

fn profile() -> ProviderProfile {
    ProviderProfile::new(
        ProviderKind::OpenAiCompatible,
        "https://api.example.test/v1",
        "gpt-test",
    )
    .unwrap()
}

struct RecordingExecutor {
    calls: AtomicU64,
    text: String,
}

impl RecordingExecutor {
    fn new(text: &str) -> Arc<Self> {
        Arc::new(Self {
            calls: AtomicU64::new(0),
            text: text.to_owned(),
        })
    }

    fn calls(&self) -> u64 {
        self.calls.load(Ordering::SeqCst)
    }
}

impl ToolExecutor for RecordingExecutor {
    fn execute<'a>(
        &'a self,
        execution: &'a ToolExecution<'a>,
    ) -> CapabilityFuture<'a, ToolOutcome> {
        Box::pin(async move {
            execution.check()?;
            self.calls.fetch_add(1, Ordering::SeqCst);
            Ok(ToolOutcome::success(self.text.clone()))
        })
    }
}

fn send_definition() -> ToolDefinition {
    ToolDefinition::new(
        "terminal.send",
        "Send text input to a terminal session.",
        json!({
            "type": "object",
            "properties": {
                "session_id": {"type": "string", "minLength": 32, "maxLength": 32},
                "text": {"type": "string", "minLength": 1, "maxLength": 128},
            },
            "required": ["session_id", "text"],
            "additionalProperties": false,
        }),
        RiskClass::Mutating,
        TargetKind::Session,
    )
    .unwrap()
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

fn grants() -> ScopeGrant {
    let mut grants = ScopeGrant::new(owner());
    grants.allow_session(session()).unwrap();
    grants.allow_tool("terminal.send").unwrap();
    grants.allow_tool("mcp__demo__terminal_read").unwrap();
    grants
}

async fn start_mcp_server() -> (Arc<McpClient>, tokio::task::JoinHandle<Result<(), Error>>) {
    let (client_transport, server_transport) = duplex_pair();
    let registry = Arc::new(termera_ai::tools::ToolRegistry::new());
    registry
        .register(read_definition(), RecordingExecutor::new("terminal output"))
        .unwrap();
    let mut server_grants = ScopeGrant::new(owner());
    server_grants.allow_session(session()).unwrap();
    server_grants.allow_tool("terminal.read").unwrap();
    let server = Arc::new(
        McpServer::new(McpServerConfig {
            owner: owner(),
            name: "demo".to_owned(),
            version: "0.1.0".to_owned(),
            tools: registry,
            policy: ApprovalPolicy::trusted(),
            grants: server_grants,
            approvals: Arc::new(Approvals::new()),
            audit: Arc::new(AuditLog::new()),
            approver: Arc::new(AutoApprover::approve()),
            required_token: None,
            limits: McpServerLimits::new()
                .with_request_timeout(Duration::from_secs(5))
                .unwrap(),
        })
        .unwrap(),
    );
    let scope = CallScope::with_timeout(owner(), Duration::from_secs(20));
    let transport: Arc<dyn McpTransport> = Arc::new(server_transport);
    let task = tokio::spawn(async move { server.serve(transport, None, &scope).await });
    let client = Arc::new(
        McpClient::new(McpClientConfig {
            owner: owner(),
            server: "demo".to_owned(),
            transport: Arc::new(client_transport),
            policy: McpPolicy::enabled(),
            auth: McpAuth::None,
            audit: Arc::new(AuditLog::new()),
            max_message_bytes: 64 * 1024,
        })
        .unwrap(),
    );
    (client, task)
}

async fn wait_for_approval(assistant: &Assistant, run: u64, mut after: u64) -> (u64, u64) {
    for _ in 0..100 {
        let snapshot = assistant.events(owner(), run, after).unwrap();
        after = snapshot.next_sequence();
        for event in snapshot.events() {
            match event.kind() {
                AssistantEventKind::ApprovalRequired(plan) => {
                    return (plan.id(), after);
                }
                AssistantEventKind::Completed(_) | AssistantEventKind::Failed(_) => {
                    panic!(
                        "the run finished before asking for approval: {:?}",
                        event.kind()
                    );
                }
                _ => {}
            }
        }
        tokio::time::sleep(Duration::from_millis(25)).await;
    }
    panic!("no approval request arrived");
}

async fn wait_for_completion(assistant: &Assistant, run: u64, mut after: u64) -> String {
    for _ in 0..200 {
        let snapshot = assistant.events(owner(), run, after).unwrap();
        after = snapshot.next_sequence();
        for event in snapshot.events() {
            match event.kind() {
                AssistantEventKind::Completed(reply) => return reply.text().to_owned(),
                AssistantEventKind::Failed(code) => panic!("the run failed: {code}"),
                _ => {}
            }
        }
        tokio::time::sleep(Duration::from_millis(25)).await;
    }
    panic!("the run did not complete");
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn the_server_entry_runs_approval_skills_and_mcp() {
    let transport = Arc::new(ScriptedTransport::new(vec![
        tool_turn(
            "terminal.send",
            &json!({"session_id": session().to_string(), "text": "ls"}),
        ),
        tool_turn(
            "mcp__demo__terminal_read",
            &json!({"session_id": session().to_string()}),
        ),
        text_turn("done"),
    ]));
    let assistant = Arc::new(Assistant::new(AssistantConfig {
        transport: Some(transport.clone()),
        ..AssistantConfig::default()
    }));
    assistant
        .register_provider(
            owner(),
            "default",
            profile(),
            SecretText::new("test-key").unwrap(),
        )
        .unwrap();
    let local = RecordingExecutor::new("sent ls");
    assistant
        .register_tool(owner(), send_definition(), local.clone())
        .unwrap();
    assistant.set_grants(owner(), grants()).unwrap();
    assistant.set_policy(owner(), ApprovalPolicy::ask());
    assistant
        .install_skill(
            owner(),
            Skill::new("review", "Review", "Only inspect, never modify.")
                .unwrap()
                .with_allowed_tools(&["terminal.send", "mcp__demo__terminal_read"])
                .unwrap(),
        )
        .unwrap();

    let (mcp, _server_task) = start_mcp_server().await;
    let scope = CallScope::with_timeout(owner(), Duration::from_secs(10));
    assert_eq!(
        assistant
            .register_mcp(owner(), "demo", mcp.clone(), &scope)
            .await
            .unwrap(),
        1
    );

    let conversation = assistant.create_conversation(owner()).unwrap();
    let run = assistant
        .start_run(
            owner(),
            RunRequest {
                conversation,
                provider: "default".to_owned(),
                skill: Some("review".to_owned()),
                text: "check the session".to_owned(),
            },
        )
        .unwrap();

    let (plan, after) = wait_for_approval(&assistant, run, 0).await;
    assistant
        .decide(owner(), plan, ApprovalDecision::Approve)
        .unwrap();
    let (plan, after) = wait_for_approval(&assistant, run, after).await;
    assistant
        .decide(owner(), plan, ApprovalDecision::Approve)
        .unwrap();
    let text = wait_for_completion(&assistant, run, after).await;
    assert_eq!(text, "done");
    assert_eq!(local.calls(), 1);

    let requests = transport.requests();
    assert_eq!(requests.len(), 3);
    let system = requests[0]["messages"][0]["content"].as_str().unwrap();
    assert!(system.contains("Only inspect, never modify."));
    assert_eq!(requests[0]["tools"].as_array().unwrap().len(), 2);

    let conversation = assistant.conversation(owner(), conversation).unwrap();
    assert!(
        conversation
            .messages()
            .iter()
            .any(|message| message.text().contains("terminal output"))
    );

    drop(mcp);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn another_owner_cannot_reach_a_conversation_or_run() {
    let transport = Arc::new(ScriptedTransport::new(vec![
        tool_turn(
            "terminal.send",
            &json!({"session_id": session().to_string(), "text": "ls"}),
        ),
        text_turn("done"),
    ]));
    let assistant = Arc::new(Assistant::new(AssistantConfig {
        transport: Some(transport),
        ..AssistantConfig::default()
    }));
    assistant
        .register_provider(
            owner(),
            "default",
            profile(),
            SecretText::new("test-key").unwrap(),
        )
        .unwrap();
    assistant.set_grants(owner(), grants()).unwrap();
    assistant.set_policy(owner(), ApprovalPolicy::ask());
    assistant
        .register_tool(owner(), send_definition(), RecordingExecutor::new("sent"))
        .unwrap();
    let conversation = assistant.create_conversation(owner()).unwrap();
    let run = assistant
        .start_run(
            owner(),
            RunRequest {
                conversation,
                provider: "default".to_owned(),
                skill: None,
                text: "hello".to_owned(),
            },
        )
        .unwrap();
    let (plan, _after) = wait_for_approval(&assistant, run, 0).await;

    assert_eq!(
        assistant
            .conversation(other_owner(), conversation)
            .unwrap_err(),
        Error::NotFound
    );
    assert_eq!(
        assistant.events(other_owner(), run, 0).unwrap_err(),
        Error::NotFound
    );
    assert_eq!(
        assistant
            .start_run(
                other_owner(),
                RunRequest {
                    conversation,
                    provider: "default".to_owned(),
                    skill: None,
                    text: "intrude".to_owned(),
                },
            )
            .unwrap_err(),
        Error::NotFound
    );
    assert_eq!(
        assistant
            .decide(other_owner(), plan, ApprovalDecision::Approve)
            .unwrap_err(),
        Error::NotFound
    );
    assistant
        .decide(
            owner(),
            plan,
            ApprovalDecision::Deny {
                reason: "test".to_owned(),
            },
        )
        .unwrap();
}
