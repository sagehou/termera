// SPDX-License-Identifier: GPL-3.0-only

//! OpenAI-compatible chat completions over Server-Sent Events.

use std::collections::VecDeque;

use serde_json::{Value, json};
use termera_domain::Error;

use super::{
    ChatEvent, FinishReason, ProviderProfile, TokenUsage,
    sse::SseEvent,
};
use crate::{
    context::{Conversation, MAX_TOOL_ARGUMENT_BYTES, MAX_TOOL_CALLS_PER_MESSAGE, Role, ToolCall},
    tools::ToolDefinition,
};

/// Build the JSON body of one streamed chat completion request.
pub(crate) fn request_body(
    profile: &ProviderProfile,
    conversation: &Conversation,
    tools: &[ToolDefinition],
) -> Result<Vec<u8>, Error> {
    let mut messages: Vec<Value> = Vec::new();
    if let Some(system) = conversation.system() {
        messages.push(json!({"role": "system", "content": system}));
    }
    for message in conversation.messages() {
        match message.role() {
            Role::System => {
                messages.push(json!({"role": "system", "content": message.text()}));
            }
            Role::User => {
                messages.push(json!({"role": "user", "content": message.text()}));
            }
            Role::Assistant => {
                let mut entry = serde_json::Map::new();
                entry.insert("role".to_owned(), json!("assistant"));
                if message.text().is_empty() {
                    entry.insert("content".to_owned(), Value::Null);
                } else {
                    entry.insert("content".to_owned(), json!(message.text()));
                }
                if !message.tool_calls().is_empty() {
                    entry.insert(
                        "tool_calls".to_owned(),
                        Value::Array(message.tool_calls().iter().map(tool_call_value).collect()),
                    );
                }
                messages.push(Value::Object(entry));
            }
            Role::Tool => {
                messages.push(json!({
                    "role": "tool",
                    "tool_call_id": message.tool_call_id().unwrap_or_default(),
                    "content": message.text(),
                }));
            }
        }
    }
    let mut body = json!({
        "model": profile.model(),
        "messages": messages,
        "stream": true,
        "stream_options": {"include_usage": true},
        "max_tokens": profile.max_output_tokens(),
    });
    if !tools.is_empty() {
        body["tools"] = Value::Array(tools.iter().map(tool_value).collect());
    }
    serde_json::to_vec(&body).map_err(|_| Error::Internal)
}

fn tool_call_value(call: &ToolCall) -> Value {
    json!({
        "id": call.id(),
        "type": "function",
        "function": {
            "name": call.name(),
            "arguments": call.arguments().to_string(),
        },
    })
}

fn tool_value(definition: &ToolDefinition) -> Value {
    json!({
        "type": "function",
        "function": {
            "name": definition.name(),
            "description": definition.description(),
            "parameters": definition.schema(),
        },
    })
}

#[derive(Debug)]
struct ToolBuilder {
    index: u64,
    id: String,
    name: String,
    arguments: String,
}

/// Streaming state for one OpenAI-compatible response.
pub(crate) struct State {
    tools: Vec<ToolBuilder>,
    usage: TokenUsage,
    finish: Option<FinishReason>,
    finished: bool,
    done: bool,
}

impl State {
    pub(crate) fn new() -> Self {
        Self {
            tools: Vec::new(),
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
        if event.data().trim() == "[DONE]" {
            self.flush_tools(pending)?;
            self.emit_finish(pending);
            self.done = true;
            return Ok(());
        }
        let value: Value = serde_json::from_str(event.data()).map_err(|_| Error::Unavailable)?;
        if let Some(error) = value.get("error").filter(|error| !error.is_null()) {
            return Err(error_from(error));
        }
        self.read_usage(&value, pending);
        let Some(choice) = value
            .get("choices")
            .and_then(Value::as_array)
            .and_then(|choices| choices.first())
        else {
            return Ok(());
        };
        if let Some(delta) = choice.get("delta") {
            if let Some(content) = delta.get("content").and_then(Value::as_str) {
                if !content.is_empty() {
                    pending.push_back(ChatEvent::Text(content.to_owned()));
                }
            }
            if let Some(calls) = delta.get("tool_calls").and_then(Value::as_array) {
                for call in calls {
                    self.extend_tool(call)?;
                }
            }
        }
        if let Some(reason) = choice.get("finish_reason").and_then(Value::as_str) {
            self.finish = Some(finish_reason(reason));
            self.flush_tools(pending)?;
            self.emit_finish(pending);
        }
        Ok(())
    }

    /// The stream ended without an explicit `[DONE]` marker.
    pub(crate) fn finish(&mut self, pending: &mut VecDeque<ChatEvent>) -> Result<(), Error> {
        if self.done {
            return Ok(());
        }
        self.flush_tools(pending)?;
        self.emit_finish(pending);
        self.done = true;
        Ok(())
    }

    fn read_usage(&mut self, value: &Value, pending: &mut VecDeque<ChatEvent>) {
        let Some(usage) = value.get("usage").filter(|usage| !usage.is_null()) else {
            return;
        };
        let input = usage
            .get("prompt_tokens")
            .and_then(Value::as_u64)
            .unwrap_or(self.usage.input());
        let output = usage
            .get("completion_tokens")
            .and_then(Value::as_u64)
            .unwrap_or(self.usage.output());
        self.usage = TokenUsage::new(input, output);
        pending.push_back(ChatEvent::Usage(self.usage));
    }

    fn extend_tool(&mut self, call: &Value) -> Result<(), Error> {
        let index = call.get("index").and_then(Value::as_u64).unwrap_or(0);
        let position = match self
            .tools
            .iter()
            .position(|builder| builder.index == index)
        {
            Some(position) => position,
            None => {
                if self.tools.len() >= MAX_TOOL_CALLS_PER_MESSAGE {
                    return Err(Error::ResourceExhausted);
                }
                self.tools.push(ToolBuilder {
                    index,
                    id: String::new(),
                    name: String::new(),
                    arguments: String::new(),
                });
                self.tools.len() - 1
            }
        };
        let builder = &mut self.tools[position];
        if let Some(id) = call.get("id").and_then(Value::as_str) {
            if !id.is_empty() {
                if id.len() > 128 {
                    return Err(Error::InvalidInput);
                }
                builder.id = id.to_owned();
            }
        }
        let Some(function) = call.get("function") else {
            return Ok(());
        };
        if let Some(name) = function.get("name").and_then(Value::as_str) {
            if !name.is_empty() {
                if name.len() > 64 {
                    return Err(Error::InvalidInput);
                }
                builder.name = name.to_owned();
            }
        }
        if let Some(arguments) = function.get("arguments").and_then(Value::as_str) {
            if builder.arguments.len() + arguments.len() > MAX_TOOL_ARGUMENT_BYTES {
                return Err(Error::ResourceExhausted);
            }
            builder.arguments.push_str(arguments);
        }
        Ok(())
    }

    fn flush_tools(&mut self, pending: &mut VecDeque<ChatEvent>) -> Result<(), Error> {
        for builder in self.tools.drain(..) {
            if builder.id.is_empty() || builder.name.is_empty() {
                return Err(Error::Unavailable);
            }
            let arguments = if builder.arguments.trim().is_empty() {
                Value::Object(serde_json::Map::new())
            } else {
                serde_json::from_str(&builder.arguments).map_err(|_| Error::InvalidInput)?
            };
            pending.push_back(ChatEvent::ToolCall(ToolCall::new(
                builder.id,
                builder.name,
                arguments,
            )?));
        }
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
        "stop" => FinishReason::Stop,
        "length" => FinishReason::Length,
        "tool_calls" | "function_call" => FinishReason::ToolUse,
        "content_filter" => FinishReason::ContentFilter,
        _ => FinishReason::Unknown,
    }
}

fn error_from(error: &Value) -> Error {
    let kind = error
        .get("code")
        .and_then(Value::as_str)
        .or_else(|| error.get("type").and_then(Value::as_str))
        .unwrap_or_default()
        .to_ascii_lowercase();
    if kind.contains("auth") || kind.contains("api_key") {
        Error::AuthenticationFailed
    } else if kind.contains("permission") {
        Error::PermissionDenied
    } else if kind.contains("rate") || kind.contains("quota") {
        Error::ResourceExhausted
    } else if kind.contains("context_length") {
        Error::InvalidInput
    } else if kind.contains("not_found") {
        Error::NotFound
    } else {
        Error::Unavailable
    }
}

#[cfg(test)]
mod tests {
    use termera_domain::{TenantId, UserId};

    use super::*;
    use crate::{
        context::Conversation,
        provider::ProviderKind,
        tools::{RiskClass, TargetKind, ToolDefinition},
    };

    fn conversation() -> Conversation {
        let owner = termera_domain::Owner {
            tenant_id: TenantId::new(1).unwrap(),
            user_id: UserId::new(1).unwrap(),
        };
        let mut conversation = Conversation::new(owner);
        conversation.set_system("be brief").unwrap();
        conversation.push_user("list files").unwrap();
        conversation
    }

    fn event(data: &str) -> SseEvent {
        SseEvent::new(None, data.to_owned())
    }

    #[test]
    fn request_body_carries_messages_tools_and_streaming() {
        let profile = ProviderProfile::new(
            ProviderKind::OpenAiCompatible,
            "https://api.example.test/v1",
            "gpt-test",
        )
        .unwrap();
        let tool = ToolDefinition::new(
            "terminal.read",
            "Read terminal output",
            json!({"type": "object", "properties": {}}),
            RiskClass::ReadOnly,
            TargetKind::Session,
        )
        .unwrap();
        let body = request_body(&profile, &conversation(), &[tool]).unwrap();
        let value: Value = serde_json::from_slice(&body).unwrap();
        assert_eq!(value["model"], "gpt-test");
        assert_eq!(value["stream"], true);
        assert_eq!(value["messages"][0]["role"], "system");
        assert_eq!(value["messages"][1]["content"], "list files");
        assert_eq!(value["tools"][0]["function"]["name"], "terminal.read");
    }

    #[test]
    fn streams_text_tool_calls_and_usage() {
        let mut state = State::new();
        let mut pending = VecDeque::new();
        state
            .map(
                &event(
                    r#"{"choices":[{"delta":{"content":"hello "},"finish_reason":null}]}"#,
                ),
                &mut pending,
            )
            .unwrap();
        state
            .map(
                &event(
                    r#"{"choices":[{"delta":{"tool_calls":[{"index":0,"id":"call_1","function":{"name":"terminal.read","arguments":"{\"path\":"}}]},"finish_reason":null}]}"#,
                ),
                &mut pending,
            )
            .unwrap();
        state
            .map(
                &event(
                    r#"{"choices":[{"delta":{"tool_calls":[{"index":0,"function":{"arguments":"\"src\"}"}}]},"finish_reason":"tool_calls"}]}"#,
                ),
                &mut pending,
            )
            .unwrap();
        state
            .map(
                &event(r#"{"choices":[],"usage":{"prompt_tokens":3,"completion_tokens":5}}"#),
                &mut pending,
            )
            .unwrap();
        state.map(&event("[DONE]"), &mut pending).unwrap();

        let events: Vec<ChatEvent> = pending.into_iter().collect();
        assert_eq!(events[0], ChatEvent::Text("hello ".to_owned()));
        let ChatEvent::ToolCall(call) = &events[1] else {
            panic!("expected a tool call");
        };
        assert_eq!(call.id(), "call_1");
        assert_eq!(call.name(), "terminal.read");
        assert_eq!(call.arguments()["path"], "src");
        assert_eq!(events[2], ChatEvent::Usage(TokenUsage::new(3, 5)));
        assert_eq!(events[3], ChatEvent::Finish(FinishReason::ToolUse));
    }

    #[test]
    fn provider_errors_map_to_domain_errors() {
        for (kind, expected) in [
            ("invalid_api_key", Error::AuthenticationFailed),
            ("rate_limit_exceeded", Error::ResourceExhausted),
            ("context_length_exceeded", Error::InvalidInput),
            ("unknown", Error::Unavailable),
        ] {
            let value = json!({"error": {"code": kind, "message": "ignored"}});
            assert_eq!(error_from(&value), expected);
        }
    }
}
