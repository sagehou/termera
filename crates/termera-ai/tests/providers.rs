// SPDX-License-Identifier: GPL-3.0-only

//! Provider streaming, bounded context, cancellation and error mapping.

use std::{collections::VecDeque, sync::Mutex, time::Duration};

use serde_json::{Value, json};
use termera_ai::{
    CallScope, ContextItem, ContextPolicy, Conversation, SecretText,
    provider::{
        ChatEvent, FinishReason, ModelBody, ModelRequest, ModelResponse, ModelTransport, Provider,
        ProviderKind, ProviderProfile, TokenUsage,
    },
};
use termera_domain::{CapabilityFuture, Error, Owner, TenantId, UserId};

fn owner() -> Owner {
    Owner {
        tenant_id: TenantId::new(1).unwrap(),
        user_id: UserId::new(1).unwrap(),
    }
}

#[derive(Clone, Debug)]
struct Recorded {
    url: String,
    headers: Vec<String>,
    body: Vec<u8>,
}

struct ScriptedBody {
    chunks: VecDeque<Vec<u8>>,
}

impl ModelBody for ScriptedBody {
    fn next_chunk<'a>(&'a mut self) -> CapabilityFuture<'a, Option<Vec<u8>>> {
        Box::pin(async move { Ok(self.chunks.pop_front()) })
    }
}

struct PendingBody;

impl ModelBody for PendingBody {
    fn next_chunk<'a>(&'a mut self) -> CapabilityFuture<'a, Option<Vec<u8>>> {
        Box::pin(std::future::pending())
    }
}

struct ScriptedResponse {
    status: u16,
    content_type: Option<String>,
    chunks: Vec<Vec<u8>>,
    pending: bool,
}

struct ScriptedTransport {
    responses: Mutex<VecDeque<ScriptedResponse>>,
    recorded: Mutex<Vec<Recorded>>,
}

impl ScriptedTransport {
    fn new(responses: Vec<ScriptedResponse>) -> Self {
        Self {
            responses: Mutex::new(responses.into()),
            recorded: Mutex::new(Vec::new()),
        }
    }

    fn recorded(&self) -> Vec<Recorded> {
        self.recorded.lock().unwrap().clone()
    }
}

impl ModelTransport for ScriptedTransport {
    fn send<'a>(
        &'a self,
        request: ModelRequest,
        _scope: &'a CallScope,
    ) -> CapabilityFuture<'a, ModelResponse> {
        Box::pin(async move {
            self.recorded.lock().unwrap().push(Recorded {
                url: request.url().to_owned(),
                headers: request
                    .headers()
                    .iter()
                    .map(|(name, _)| name.clone())
                    .collect(),
                body: request.body().to_vec(),
            });
            let response = self
                .responses
                .lock()
                .unwrap()
                .pop_front()
                .ok_or(Error::Unavailable)?;
            let body: Box<dyn ModelBody> = if response.pending {
                Box::new(PendingBody)
            } else {
                Box::new(ScriptedBody {
                    chunks: response.chunks.into(),
                })
            };
            Ok(ModelResponse::new(
                response.status,
                response.content_type,
                body,
            ))
        })
    }
}

fn event_stream(chunks: &[Value]) -> Vec<u8> {
    let mut bytes = Vec::new();
    for chunk in chunks {
        bytes.extend_from_slice(b"data: ");
        bytes.extend_from_slice(chunk.to_string().as_bytes());
        bytes.extend_from_slice(b"\n\n");
    }
    bytes.extend_from_slice(b"data: [DONE]\n\n");
    bytes
}

fn openai_profile() -> ProviderProfile {
    ProviderProfile::new(
        ProviderKind::OpenAiCompatible,
        "https://api.example.test/v1",
        "gpt-test",
    )
    .unwrap()
}

fn conversation() -> Conversation {
    let mut conversation = Conversation::new(owner());
    conversation.set_system("be brief").unwrap();
    conversation.push_user("hello").unwrap();
    conversation
}

fn scope() -> CallScope {
    CallScope::with_timeout(owner(), Duration::from_secs(5))
}

#[tokio::test]
async fn openai_stream_yields_text_tool_calls_and_usage() {
    let arguments = json!({"session_id": "00000000000000000000000000000001"}).to_string();
    let transport = std::sync::Arc::new(ScriptedTransport::new(vec![ScriptedResponse {
        status: 200,
        content_type: Some("text/event-stream; charset=utf-8".to_owned()),
        chunks: vec![event_stream(&[
            json!({"choices": [{"delta": {"content": "hi"}, "finish_reason": null}]}),
            json!({"choices": [{"delta": {"tool_calls": [{"index": 0, "id": "call_1", "function": {"name": "terminal.read", "arguments": arguments}}]}, "finish_reason": "tool_calls"}]}),
            json!({"choices": [], "usage": {"prompt_tokens": 4, "completion_tokens": 6}}),
        ])],
        pending: false,
    }]));
    let provider = Provider::new(
        openai_profile(),
        SecretText::new("test-key").unwrap(),
        transport.clone(),
    );
    let conversation = conversation();
    let scope = scope();
    let mut session = provider.open(&conversation, &[], &scope).await.unwrap();

    let mut text = String::new();
    let mut calls = Vec::new();
    let mut usage = TokenUsage::default();
    let mut finish = None;
    while let Some(event) = session.next(&scope).await.unwrap() {
        match event {
            ChatEvent::Text(delta) => text.push_str(&delta),
            ChatEvent::ToolCall(call) => calls.push(call),
            ChatEvent::Usage(value) => usage = value,
            ChatEvent::Finish(reason) => finish = Some(reason),
        }
    }
    assert_eq!(text, "hi");
    assert_eq!(calls.len(), 1);
    assert_eq!(calls[0].name(), "terminal.read");
    assert_eq!(usage, TokenUsage::new(4, 6));
    assert_eq!(finish, Some(FinishReason::ToolUse));

    let recorded = transport.recorded();
    assert_eq!(
        recorded[0].url,
        "https://api.example.test/v1/chat/completions"
    );
    assert!(recorded[0].headers.contains(&"Authorization".to_owned()));
    let body: Value = serde_json::from_slice(&recorded[0].body).unwrap();
    assert_eq!(body["model"], "gpt-test");
    assert_eq!(body["messages"][0]["role"], "system");
    assert_eq!(body["stream"], true);
}

#[tokio::test]
async fn context_attachments_refuse_secrets_without_authorization() {
    let mut conversation = conversation();
    let item = ContextItem::terminal_output("build", "db_password=hunter2").unwrap();
    assert_eq!(
        conversation.attach(item.clone(), ContextPolicy::new()),
        Err(Error::PermissionDenied)
    );
    assert!(
        conversation
            .attach(item, ContextPolicy::with_secret_authorization())
            .is_ok()
    );
    assert!(
        conversation
            .messages()
            .last()
            .unwrap()
            .text()
            .contains("terminal output")
    );
}

#[tokio::test]
async fn provider_status_errors_map_to_stable_codes() {
    for (status, expected) in [
        (401, Error::AuthenticationFailed),
        (403, Error::PermissionDenied),
        (429, Error::ResourceExhausted),
        (503, Error::Unavailable),
    ] {
        let transport = std::sync::Arc::new(ScriptedTransport::new(vec![ScriptedResponse {
            status,
            content_type: Some("application/json".to_owned()),
            chunks: vec![b"{\"error\":{\"message\":\"ignored\"}}".to_vec()],
            pending: false,
        }]));
        let provider = Provider::new(
            openai_profile(),
            SecretText::new("test-key").unwrap(),
            transport,
        );
        let conversation = conversation();
        let scope = scope();
        let error = match provider.open(&conversation, &[], &scope).await {
            Ok(_) => panic!("expected a provider error"),
            Err(error) => error,
        };
        assert_eq!(error, expected);
    }
}

#[tokio::test]
async fn a_cancelled_scope_stops_the_stream() {
    let transport = std::sync::Arc::new(ScriptedTransport::new(vec![ScriptedResponse {
        status: 200,
        content_type: Some("text/event-stream".to_owned()),
        chunks: Vec::new(),
        pending: true,
    }]));
    let provider = Provider::new(
        openai_profile(),
        SecretText::new("test-key").unwrap(),
        transport,
    );
    let conversation = conversation();
    let scope = scope();
    let mut session = provider.open(&conversation, &[], &scope).await.unwrap();
    scope.cancellation().cancel();
    assert_eq!(session.next(&scope).await.unwrap_err(), Error::Cancelled);
}

#[tokio::test]
async fn oversized_streams_are_bounded() {
    let chunks = vec![vec![b'x'; 256]];
    let transport = std::sync::Arc::new(ScriptedTransport::new(vec![ScriptedResponse {
        status: 200,
        content_type: Some("text/event-stream".to_owned()),
        chunks,
        pending: false,
    }]));
    let profile = openai_profile().with_max_response_bytes(64).unwrap();
    let provider = Provider::new(profile, SecretText::new("test-key").unwrap(), transport);
    let conversation = conversation();
    let scope = scope();
    let mut session = provider.open(&conversation, &[], &scope).await.unwrap();
    assert_eq!(
        session.next(&scope).await.unwrap_err(),
        Error::ResourceExhausted
    );
}

#[tokio::test]
async fn anthropic_requests_and_streams_use_the_messages_api() {
    let transport = std::sync::Arc::new(ScriptedTransport::new(vec![ScriptedResponse {
        status: 200,
        content_type: Some("text/event-stream".to_owned()),
        chunks: vec![event_stream(&[
            json!({"type": "message_start", "message": {"usage": {"input_tokens": 2}}}),
            json!({"type": "content_block_delta", "index": 0, "delta": {"type": "text_delta", "text": "ok"}}),
            json!({"type": "message_delta", "delta": {"stop_reason": "end_turn"}, "usage": {"output_tokens": 1}}),
            json!({"type": "message_stop"}),
        ])],
        pending: false,
    }]));
    let profile = ProviderProfile::new(
        ProviderKind::AnthropicCompatible,
        "https://api.anthropic.com/v1",
        "claude-test",
    )
    .unwrap();
    let provider = Provider::new(
        profile,
        SecretText::new("test-key").unwrap(),
        transport.clone(),
    );
    let conversation = conversation();
    let scope = scope();
    let mut session = provider.open(&conversation, &[], &scope).await.unwrap();
    let mut text = String::new();
    let mut finish = None;
    let mut usage = TokenUsage::default();
    while let Some(event) = session.next(&scope).await.unwrap() {
        match event {
            ChatEvent::Text(delta) => text.push_str(&delta),
            ChatEvent::Finish(reason) => finish = Some(reason),
            ChatEvent::Usage(value) => usage = value,
            ChatEvent::ToolCall(_) => {}
        }
    }
    assert_eq!(text, "ok");
    assert_eq!(finish, Some(FinishReason::Stop));
    assert_eq!(usage, TokenUsage::new(2, 1));
    let recorded = transport.recorded();
    assert_eq!(recorded[0].url, "https://api.anthropic.com/v1/messages");
    assert!(recorded[0].headers.contains(&"x-api-key".to_owned()));
    let body: Value = serde_json::from_slice(&recorded[0].body).unwrap();
    assert_eq!(body["system"], "be brief");
}
