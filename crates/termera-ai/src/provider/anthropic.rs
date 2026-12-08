// SPDX-License-Identifier: GPL-3.0-only

//! Anthropic-compatible messages API over Server-Sent Events.

use std::collections::VecDeque;

use serde_json::{Value, json};
use termera_domain::Error;

use super::{ChatEvent, FinishReason, ProviderProfile, TokenUsage, sse::SseEvent};
use crate::{
    context::{Conversation, MAX_TOOL_ARGUMENT_BYTES, Role, ToolCall},
    tools::ToolDefinition,
};

/// Build the JSON body of one streamed messages request.
pub(crate) fn request_body(
    profile: &ProviderProfile,
    conversation: &Conversation,
    tools: &[ToolDefinition],
) -> Result<Vec<u8>, Error> {
    let mut system: Vec<&str> = Vec::new();
    if let Some(text) = conversation.system() {
        system.push(text);
    }
    let mut messages: Vec<Value> = Vec::new();
    for message in conversation.messages() {
        match message.role() {
            Role::System => system.push(message.text()),
            Role::User => messages.push(json!({
                "role": "user",
                "content": [{"type": "text", "text": message.text()}],
            })),
            Role::Assistant => {
                let mut blocks: Vec<Value> = Vec::new();
                if !message.text().is_empty() {
                    blocks.push(json!({"type": "text", "text": message.text()}));
                }
                for call in message.tool_calls() {
                    blocks.push(json!({
                        "type": "tool_use",
                        "id": call.id(),
                        "name": call.name(),
                        "input": call.arguments(),
                    }));
                }
                if !blocks.is_empty() {
                    messages.push(json!({"role": "assistant", "content": blocks}));
                }
            }
            Role::Tool => {
                let block = json!({
                    "type": "tool_result",
                    "tool_use_id": message.tool_call_id().unwrap_or_default(),
                    "content": [{"type": "text", "text": message.text()}],
                    "is_error": message.is_error(),
                });
                if append_tool_result(&mut messages, block.clone()) {
                    continue;
                }
                messages.push(json!({"role": "user", "content": [block]}));
            }
        }
    }
    let mut body = json!({
        "model": profile.model(),
        "max_tokens": profile.max_output_tokens(),
        "stream": true,
        "messages": messages,
    });
    if !system.is_empty() {
        body["system"] = json!(system.join("\n\n"));
    }
    if !tools.is_empty() {
        body["tools"] = Value::Array(
            tools
                .iter()
                .map(|definition| {
                    json!({
                        "name": definition.name(),
                        "description": definition.description(),
                        "input_schema": definition.schema(),
                    })
                })
                .collect(),
        );
    }
    serde_json::to_vec(&body).map_err(|_| Error::Internal)
}

/// Merge a tool result into the previous user message when it only holds tool
/// results, which is how the Messages API expects parallel calls to appear.
fn append_tool_result(messages: &mut [Value], block: Value) -> bool {
    let Some(last) = messages.last_mut() else {
        return false;
    };
    if last.get("role").and_then(Value::as_str) != Some("user") {
        return false;
    }
    let Some(blocks) = last.get_mut("content").and_then(Value::as_array_mut) else {
        return false;
    };
    if !blocks
        .iter()
        .all(|block| block.get("type").and_then(Value::as_str) == Some("tool_result"))
    {
        return false;
    }
    blocks.push(block);
    true
}

#[derive(Debug)]
struct ToolBuilder {
    id: String,
    name: String,
    arguments: String,
}

/// Streaming state for one Anthropic-compatible response.
pub(crate) struct State {
    tool: Option<ToolBuilder>,
    usage: TokenUsage,
    finish: Option<FinishReason>,
    finished: bool,
    done: bool,
}

impl State {
    pub(crate) fn new() -> Self {
        Self {
            tool: None,
            usage: TokenUsage::default(),
            finish: None,
            finished: false,
            done: false,
        }
    }

    pub(crate) fn map(
        &mut self,
        event: &SseEvent,
        pending: &mut VecDeque<ChatEvent>,
    ) -> Result<(), Error> {
        if self.done {
            return Ok(());
        }
        let value: Value = serde_json::from_str(event.data()).map_err(|_| Error::Unavailable)?;
        let kind = value
            .get("type")
            .and_then(Value::as_str)
            .or_else(|| event.event())
            .unwrap_or_default();
        match kind {
            "message_start" => {
                if let Some(input) = value
                    .pointer("/message/usage/input_tokens")
                    .and_then(Value::as_u64)
                {
                    self.usage = TokenUsage::new(input, self.usage.output());
                }
            }
            "content_block_start" => {
                let Some(block) = value.get("content_block") else {
                    return Ok(());
                };
                match block
                    .get("type")
                    .and_then(Value::as_str)
                    .unwrap_or_default()
                {
                    "tool_use" => self.start_tool(block)?,
                    "text" => {
                        if let Some(text) = block.get("text").and_then(Value::as_str) {
                            if !text.is_empty() {
                                pending.push_back(ChatEvent::Text(text.to_owned()));
                            }
                        }
                    }
                    _ => {}
                }
            }
            "content_block_delta" => {
                let Some(delta) = value.get("delta") else {
                    return Ok(());
                };
                match delta
                    .get("type")
                    .and_then(Value::as_str)
                    .unwrap_or_default()
                {
                    "text_delta" => {
                        if let Some(text) = delta.get("text").and_then(Value::as_str) {
                            if !text.is_empty() {
                                pending.push_back(ChatEvent::Text(text.to_owned()));
                            }
                        }
                    }
                    "input_json_delta" => {
                        if let Some(fragment) = delta.get("partial_json").and_then(Value::as_str) {
                            self.extend_tool(fragment)?;
                        }
                    }
                    _ => {}
                }
            }
            "content_block_stop" => self.flush_tool(pending)?,
            "message_delta" => {
                if let Some(reason) = value.pointer("/delta/stop_reason").and_then(Value::as_str) {
                    self.finish = Some(finish_reason(reason));
                }
                if let Some(output) = value
                    .pointer("/usage/output_tokens")
                    .and_then(Value::as_u64)
                {
                    self.usage = TokenUsage::new(self.usage.input(), output);
                }
            }
            "message_stop" => {
                self.flush_tool(pending)?;
                pending.push_back(ChatEvent::Usage(self.usage));
                self.emit_finish(pending);
                self.done = true;
            }
            "error" => return Err(error_from(&value)),
            _ => {}
        }
        Ok(())
    }

    pub(crate) fn finish(&mut self, pending: &mut VecDeque<ChatEvent>) -> Result<(), Error> {
        if self.done {
            return Ok(());
        }
        self.flush_tool(pending)?;
        pending.push_back(ChatEvent::Usage(self.usage));
        self.emit_finish(pending);
        self.done = true;
        Ok(())
    }

    fn start_tool(&mut self, block: &Value) -> Result<(), Error> {
        if self.tool.is_some() {
            return Err(Error::Unavailable);
        }
        let id = block.get("id").and_then(Value::as_str).unwrap_or_default();
        let name = block
            .get("name")
            .and_then(Value::as_str)
            .unwrap_or_default();
        if id.is_empty() || id.len() > 128 || name.is_empty() || name.len() > 64 {
            return Err(Error::Unavailable);
        }
        self.tool = Some(ToolBuilder {
            id: id.to_owned(),
            name: name.to_owned(),
            arguments: String::new(),
        });
        Ok(())
    }

    fn extend_tool(&mut self, fragment: &str) -> Result<(), Error> {
        let Some(tool) = self.tool.as_mut() else {
            return Err(Error::Unavailable);
        };
        if tool.arguments.len() + fragment.len() > MAX_TOOL_ARGUMENT_BYTES {
            return Err(Error::ResourceExhausted);
        }
        tool.arguments.push_str(fragment);
        Ok(())
    }

    fn flush_tool(&mut self, pending: &mut VecDeque<ChatEvent>) -> Result<(), Error> {
        let Some(tool) = self.tool.take() else {
            return Ok(());
        };
        let arguments = if tool.arguments.trim().is_empty() {
            Value::Object(serde_json::Map::new())
        } else {
            serde_json::from_str(&tool.arguments).map_err(|_| Error::InvalidInput)?
        };
        pending.push_back(ChatEvent::ToolCall(ToolCall::new(
            tool.id, tool.name, arguments,
        )?));
        Ok(())
    }

    fn emit_finish(&mut self, pending: &mut VecDeque<ChatEvent>) {
        if self.finished {
            return;
        }
        self.finished = true;
        pending.push_back(ChatEvent::Finish(
            self.finish.unwrap_or(FinishReason::Unknown),
        ));
    }
}

fn finish_reason(reason: &str) -> FinishReason {
    match reason {
        "end_turn" | "stop_sequence" => FinishReason::Stop,
        "max_tokens" => FinishReason::Length,
        "tool_use" => FinishReason::ToolUse,
        "refusal" => FinishReason::ContentFilter,
        _ => FinishReason::Unknown,
    }
}

fn error_from(value: &Value) -> Error {
    match value
        .pointer("/error/type")
        .and_then(Value::as_str)
        .unwrap_or_default()
    {
        "authentication_error" => Error::AuthenticationFailed,
        "permission_error" => Error::PermissionDenied,
        "rate_limit_error" => Error::ResourceExhausted,
        "invalid_request_error" => Error::InvalidInput,
        "not_found_error" => Error::NotFound,
        _ => Error::Unavailable,
    }
}

#[cfg(test)]
mod tests {
    use termera_domain::{Owner, TenantId, UserId};

    use super::*;
    use crate::{
        provider::ProviderKind,
        tools::{RiskClass, TargetKind, ToolDefinition},
    };

    fn conversation() -> Conversation {
        let owner = Owner {
            tenant_id: TenantId::new(1).unwrap(),
            user_id: UserId::new(1).unwrap(),
        };
        let mut conversation = Conversation::new(owner);
        conversation.set_system("be brief").unwrap();
        conversation.push_user("list files").unwrap();
        conversation
    }

    fn event(kind: &str, data: &str) -> SseEvent {
        SseEvent::new(Some(kind.to_owned()), data.to_owned())
    }

    #[test]
    fn request_body_merges_tool_results_into_one_user_turn() {
        let profile = ProviderProfile::new(
            ProviderKind::AnthropicCompatible,
            "https://api.anthropic.com/v1",
            "claude-test",
        )
        .unwrap();
        let mut conversation = conversation();
        let call = ToolCall::new("call_1", "terminal.read", json!({"path": "src"})).unwrap();
        conversation.push_assistant("", vec![call]).unwrap();
        conversation
            .push_tool("call_1", "terminal.read", "one", false)
            .unwrap();
        conversation
            .push_tool("call_1", "terminal.read", "two", true)
            .unwrap();
        let tool = ToolDefinition::new(
            "terminal.read",
            "Read terminal output",
            json!({"type": "object"}),
            RiskClass::ReadOnly,
            TargetKind::Session,
        )
        .unwrap();
        let body = request_body(&profile, &conversation, &[tool]).unwrap();
        let value: Value = serde_json::from_slice(&body).unwrap();
        assert_eq!(value["system"], "be brief");
        assert_eq!(value["messages"][0]["content"][0]["text"], "list files");
        assert_eq!(value["messages"][1]["content"][0]["type"], "tool_use");
        let results = value["messages"][2]["content"].as_array().unwrap();
        assert_eq!(results.len(), 2);
        assert_eq!(results[1]["is_error"], true);
        assert_eq!(value["tools"][0]["input_schema"]["type"], "object");
    }

    #[test]
    fn streams_text_tool_use_and_stop_reason() {
        let mut state = State::new();
        let mut pending = VecDeque::new();
        state
            .map(
                &event(
                    "message_start",
                    r#"{"type":"message_start","message":{"usage":{"input_tokens":7}}}"#,
                ),
                &mut pending,
            )
            .unwrap();
        state
            .map(
                &event(
                    "content_block_start",
                    r#"{"type":"content_block_start","index":0,"content_block":{"type":"text","text":""}}"#,
                ),
                &mut pending,
            )
            .unwrap();
        state
            .map(
                &event(
                    "content_block_delta",
                    r#"{"type":"content_block_delta","index":0,"delta":{"type":"text_delta","text":"hello"}}"#,
                ),
                &mut pending,
            )
            .unwrap();
        state
            .map(
                &event(
                    "content_block_start",
                    r#"{"type":"content_block_start","index":1,"content_block":{"type":"tool_use","id":"call_2","name":"terminal.read"}}"#,
                ),
                &mut pending,
            )
            .unwrap();
        state
            .map(
                &event(
                    "content_block_delta",
                    r#"{"type":"content_block_delta","index":1,"delta":{"type":"input_json_delta","partial_json":"{\"path\":\"src\"}"}}"#,
                ),
                &mut pending,
            )
            .unwrap();
        state
            .map(
                &event(
                    "content_block_stop",
                    r#"{"type":"content_block_stop","index":1}"#,
                ),
                &mut pending,
            )
            .unwrap();
        state
            .map(
                &event(
                    "message_delta",
                    r#"{"type":"message_delta","delta":{"stop_reason":"tool_use"},"usage":{"output_tokens":4}}"#,
                ),
                &mut pending,
            )
            .unwrap();
        state
            .map(
                &event("message_stop", r#"{"type":"message_stop"}"#),
                &mut pending,
            )
            .unwrap();

        let events: Vec<ChatEvent> = pending.into_iter().collect();
        assert_eq!(events[0], ChatEvent::Text("hello".to_owned()));
        let ChatEvent::ToolCall(call) = &events[1] else {
            panic!("expected a tool call");
        };
        assert_eq!(call.arguments()["path"], "src");
        assert_eq!(events[2], ChatEvent::Usage(TokenUsage::new(7, 4)));
        assert_eq!(events[3], ChatEvent::Finish(FinishReason::ToolUse));
    }

    #[test]
    fn error_events_map_to_domain_errors() {
        let error = event(
            "error",
            r#"{"type":"error","error":{"type":"overloaded_error","message":"ignored"}}"#,
        );
        let mut state = State::new();
        let mut pending = VecDeque::new();
        assert_eq!(state.map(&error, &mut pending), Err(Error::Unavailable));
    }
}
