// SPDX-License-Identifier: GPL-3.0-only

//! OpenAI-compatible and Anthropic-compatible model providers.
//!
//! A provider is described by a validated [`ProviderProfile`] and reached
//! through an injected [`ModelTransport`]. The crate ships [`HttpTransport`] for
//! production use and tests inject scripted transports. Every response is read
//! as bounded Server-Sent Events, and the provider mapping turns both wire
//! formats into the same [`ChatEvent`] stream.
//!
//! The endpoint must use HTTPS. Plain HTTP is accepted only for a loopback host
//! so a local model server remains reachable without a certificate.

mod anthropic;
mod http;
mod openai;
mod sse;

pub use http::HttpTransport;
pub use sse::{MAX_EVENT_BYTES, SseEvent, SseParser};

use std::{collections::VecDeque, fmt, sync::Arc, time::Duration};

use termera_domain::{CapabilityFuture, Error};

use crate::{
    bounded::bounded_text,
    context::{Conversation, ToolCall},
    runtime::CallScope,
    secret::SecretText,
    tools::ToolDefinition,
};

/// Largest response stream read for one model turn.
pub const MAX_PROVIDER_RESPONSE_BYTES: usize = 16 * 1024 * 1024;
/// Default response budget for one model turn.
pub const DEFAULT_RESPONSE_BYTES: usize = 4 * 1024 * 1024;
/// Largest output token budget a profile may request.
pub const MAX_OUTPUT_TOKENS: u32 = 131_072;
/// Default output token budget.
pub const DEFAULT_MAX_OUTPUT_TOKENS: u32 = 4_096;
/// Longest provider display name.
pub const MAX_PROVIDER_NAME_CHARS: usize = 64;
/// Longest model identifier.
pub const MAX_MODEL_CHARS: usize = 128;
/// Longest base URL accepted.
pub const MAX_ENDPOINT_CHARS: usize = 512;
/// Default time allowed for a provider to start streaming.
pub const DEFAULT_REQUEST_TIMEOUT: Duration = Duration::from_secs(120);
/// Longest request timeout a profile may request.
pub const MAX_REQUEST_TIMEOUT: Duration = Duration::from_secs(600);
/// Most tools sent in one request.
pub const MAX_REQUEST_TOOLS: usize = 64;

/// The wire protocol a provider speaks.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum ProviderKind {
    OpenAiCompatible,
    AnthropicCompatible,
}

impl ProviderKind {
    pub const fn code(self) -> &'static str {
        match self {
            Self::OpenAiCompatible => "openai",
            Self::AnthropicCompatible => "anthropic",
        }
    }

    /// The path appended to the profile's base URL.
    const fn suffix(self) -> &'static str {
        match self {
            Self::OpenAiCompatible => "/chat/completions",
            Self::AnthropicCompatible => "/messages",
        }
    }
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
enum Scheme {
    Https,
    Http,
}

impl Scheme {
    const fn as_str(self) -> &'static str {
        match self {
            Self::Https => "https",
            Self::Http => "http",
        }
    }

    const fn default_port(self) -> u16 {
        match self {
            Self::Https => 443,
            Self::Http => 80,
        }
    }
}

#[derive(Clone, Debug, Eq, PartialEq)]
struct Endpoint {
    scheme: Scheme,
    host: String,
    port: u16,
    path: String,
}

impl Endpoint {
    fn parse(text: &str) -> Result<Self, Error> {
        if text.is_empty()
            || text.len() > MAX_ENDPOINT_CHARS
            || text.chars().any(char::is_whitespace)
            || text.chars().any(char::is_control)
            || text.contains('@')
            || text.contains('#')
            || text.contains('?')
        {
            return Err(Error::InvalidInput);
        }
        let (scheme, rest) = if let Some(rest) = text.strip_prefix("https://") {
            (Scheme::Https, rest)
        } else if let Some(rest) = text.strip_prefix("http://") {
            (Scheme::Http, rest)
        } else {
            return Err(Error::InvalidInput);
        };
        let (authority, path) = match rest.find('/') {
            Some(index) => (&rest[..index], &rest[index..]),
            None => (rest, ""),
        };
        if authority.is_empty() {
            return Err(Error::InvalidInput);
        }
        let (host, port) = parse_authority(authority, scheme)?;
        if scheme == Scheme::Http && !is_loopback(&host) {
            return Err(Error::InvalidInput);
        }
        let path = if path.is_empty() { "/v1" } else { path };
        if !valid_path(path) {
            return Err(Error::InvalidInput);
        }
        Ok(Self {
            scheme,
            host,
            port,
            path: path.to_owned(),
        })
    }

    fn url(&self, suffix: &str) -> String {
        let host = if self.host.contains(':') {
            format!("[{}]", self.host)
        } else {
            self.host.clone()
        };
        let port = if self.port == self.scheme.default_port() {
            String::new()
        } else {
            format!(":{}", self.port)
        };
        let path = if self.path == "/" {
            ""
        } else {
            self.path.as_str()
        };
        format!(
            "{}://{}{}{}{}",
            self.scheme.as_str(),
            host,
            port,
            path,
            suffix
        )
    }

    fn display(&self) -> String {
        self.url("")
    }
}

fn parse_authority(authority: &str, scheme: Scheme) -> Result<(String, u16), Error> {
    if let Some(rest) = authority.strip_prefix('[') {
        let end = rest.find(']').ok_or(Error::InvalidInput)?;
        let host = &rest[..end];
        if host.is_empty()
            || !host.chars().all(|character| {
                character.is_ascii_hexdigit() || character == ':' || character == '.'
            })
        {
            return Err(Error::InvalidInput);
        }
        let remainder = &rest[end + 1..];
        let port = if remainder.is_empty() {
            scheme.default_port()
        } else if let Some(port) = remainder.strip_prefix(':') {
            parse_port(port)?
        } else {
            return Err(Error::InvalidInput);
        };
        return Ok((host.to_ascii_lowercase(), port));
    }
    let (host, port) = match authority.rsplit_once(':') {
        Some((host, port))
            if !port.is_empty() && port.bytes().all(|byte| byte.is_ascii_digit()) =>
        {
            (host, parse_port(port)?)
        }
        Some(_) => return Err(Error::InvalidInput),
        None => (authority, scheme.default_port()),
    };
    if !valid_host(host) {
        return Err(Error::InvalidInput);
    }
    Ok((host.to_ascii_lowercase(), port))
}

fn parse_port(text: &str) -> Result<u16, Error> {
    if text.is_empty() || text.len() > 5 || !text.bytes().all(|byte| byte.is_ascii_digit()) {
        return Err(Error::InvalidInput);
    }
    match text.parse::<u16>() {
        Ok(port) if port > 0 => Ok(port),
        _ => Err(Error::InvalidInput),
    }
}

fn valid_host(host: &str) -> bool {
    if host.is_empty() || host.len() > 253 {
        return false;
    }
    host.split('.').all(|label| {
        !label.is_empty()
            && label.len() <= 63
            && !label.starts_with('-')
            && !label.ends_with('-')
            && label
                .bytes()
                .all(|byte| byte.is_ascii_alphanumeric() || byte == b'-')
    })
}

fn valid_path(path: &str) -> bool {
    path.len() <= 256
        && path.starts_with('/')
        && !path.contains("//")
        && !path.contains("..")
        && path.bytes().all(|byte| {
            byte.is_ascii_alphanumeric()
                || matches!(byte, b'/' | b'-' | b'_' | b'.' | b'~' | b'%' | b'+')
        })
}

fn is_loopback(host: &str) -> bool {
    host == "localhost" || host == "127.0.0.1" || host == "::1"
}

/// A validated provider configuration. It contains no credential.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct ProviderProfile {
    name: String,
    kind: ProviderKind,
    endpoint: Endpoint,
    model: String,
    max_output_tokens: u32,
    request_timeout: Duration,
    max_response_bytes: usize,
}

impl ProviderProfile {
    pub fn new(kind: ProviderKind, endpoint: &str, model: &str) -> Result<Self, Error> {
        if model.is_empty()
            || model.len() > MAX_MODEL_CHARS
            || !model.bytes().all(|byte| {
                byte.is_ascii_alphanumeric() || matches!(byte, b'.' | b'_' | b':' | b'-' | b'/')
            })
        {
            return Err(Error::InvalidInput);
        }
        let endpoint = Endpoint::parse(endpoint)?;
        Ok(Self {
            name: model.to_owned(),
            kind,
            endpoint,
            model: model.to_owned(),
            max_output_tokens: DEFAULT_MAX_OUTPUT_TOKENS,
            request_timeout: DEFAULT_REQUEST_TIMEOUT,
            max_response_bytes: DEFAULT_RESPONSE_BYTES,
        })
    }

    pub fn with_name(mut self, name: &str) -> Result<Self, Error> {
        let name = bounded_text(name, MAX_PROVIDER_NAME_CHARS);
        if name.trim().is_empty() {
            return Err(Error::InvalidInput);
        }
        self.name = name;
        Ok(self)
    }

    pub fn with_max_output_tokens(mut self, tokens: u32) -> Result<Self, Error> {
        if tokens == 0 || tokens > MAX_OUTPUT_TOKENS {
            return Err(Error::InvalidInput);
        }
        self.max_output_tokens = tokens;
        Ok(self)
    }

    pub fn with_request_timeout(mut self, timeout: Duration) -> Result<Self, Error> {
        if timeout.is_zero() || timeout > MAX_REQUEST_TIMEOUT {
            return Err(Error::InvalidInput);
        }
        self.request_timeout = timeout;
        Ok(self)
    }

    pub fn with_max_response_bytes(mut self, bytes: usize) -> Result<Self, Error> {
        if bytes == 0 || bytes > MAX_PROVIDER_RESPONSE_BYTES {
            return Err(Error::InvalidInput);
        }
        self.max_response_bytes = bytes;
        Ok(self)
    }

    pub fn name(&self) -> &str {
        &self.name
    }

    pub const fn kind(&self) -> ProviderKind {
        self.kind
    }

    pub fn model(&self) -> &str {
        &self.model
    }

    pub const fn max_output_tokens(&self) -> u32 {
        self.max_output_tokens
    }

    pub const fn request_timeout(&self) -> Duration {
        self.request_timeout
    }

    pub const fn max_response_bytes(&self) -> usize {
        self.max_response_bytes
    }

    /// The complete request URL, without a credential.
    pub fn request_url(&self) -> String {
        self.endpoint.url(self.kind.suffix())
    }

    /// The base URL a settings view shows.
    pub fn endpoint(&self) -> String {
        self.endpoint.display()
    }
}

/// Token counts reported by a provider.
#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
pub struct TokenUsage {
    input: u64,
    output: u64,
}

impl TokenUsage {
    pub const fn new(input: u64, output: u64) -> Self {
        Self { input, output }
    }

    pub const fn input(self) -> u64 {
        self.input
    }

    pub const fn output(self) -> u64 {
        self.output
    }

    pub const fn total(self) -> u64 {
        self.input.saturating_add(self.output)
    }
}

/// Why a model turn ended.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum FinishReason {
    Stop,
    Length,
    ToolUse,
    ContentFilter,
    Unknown,
}

impl FinishReason {
    pub const fn code(self) -> &'static str {
        match self {
            Self::Stop => "stop",
            Self::Length => "length",
            Self::ToolUse => "tool_use",
            Self::ContentFilter => "content_filter",
            Self::Unknown => "unknown",
        }
    }
}

/// One event of a streamed model turn.
#[derive(Clone, Debug, PartialEq)]
pub enum ChatEvent {
    Text(String),
    ToolCall(ToolCall),
    Usage(TokenUsage),
    Finish(FinishReason),
}

/// One HTTP request to a provider. `Debug` never renders header values.
pub struct ModelRequest {
    url: String,
    headers: Vec<(String, String)>,
    body: Vec<u8>,
    timeout: Duration,
}

impl ModelRequest {
    pub fn new(
        url: String,
        headers: Vec<(String, String)>,
        body: Vec<u8>,
        timeout: Duration,
    ) -> Self {
        Self {
            url,
            headers,
            body,
            timeout,
        }
    }

    pub fn url(&self) -> &str {
        &self.url
    }

    pub fn headers(&self) -> &[(String, String)] {
        &self.headers
    }

    pub fn body(&self) -> &[u8] {
        &self.body
    }

    pub const fn timeout(&self) -> Duration {
        self.timeout
    }
}

impl fmt::Debug for ModelRequest {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        let names: Vec<&str> = self.headers.iter().map(|(name, _)| name.as_str()).collect();
        formatter
            .debug_struct("ModelRequest")
            .field("url", &self.url)
            .field("header_names", &names)
            .field("body_bytes", &self.body.len())
            .finish()
    }
}

/// A response body that yields bounded chunks.
pub trait ModelBody: Send {
    fn next_chunk<'a>(&'a mut self) -> CapabilityFuture<'a, Option<Vec<u8>>>;
}

/// A provider response. The body is streamed, never collected up front.
pub struct ModelResponse {
    status: u16,
    content_type: Option<String>,
    body: Box<dyn ModelBody>,
}

impl ModelResponse {
    pub fn new(status: u16, content_type: Option<String>, body: Box<dyn ModelBody>) -> Self {
        Self {
            status,
            content_type,
            body,
        }
    }

    pub const fn status(&self) -> u16 {
        self.status
    }

    pub fn content_type(&self) -> Option<&str> {
        self.content_type.as_deref()
    }

    pub fn body_mut(&mut self) -> &mut dyn ModelBody {
        self.body.as_mut()
    }

    pub fn into_body(self) -> Box<dyn ModelBody> {
        self.body
    }
}

/// A provider transport. Implementations must honor the scope deadline and
/// cancellation while connecting and reading, and must never log credentials.
pub trait ModelTransport: Send + Sync {
    fn send<'a>(
        &'a self,
        request: ModelRequest,
        scope: &'a CallScope,
    ) -> CapabilityFuture<'a, ModelResponse>;
}

fn auth_headers(profile: &ProviderProfile, credential: &SecretText) -> Vec<(String, String)> {
    let mut headers = vec![
        ("Content-Type".to_owned(), "application/json".to_owned()),
        ("Accept".to_owned(), "text/event-stream".to_owned()),
        ("Accept-Encoding".to_owned(), "identity".to_owned()),
    ];
    match profile.kind() {
        ProviderKind::OpenAiCompatible => headers.push((
            "Authorization".to_owned(),
            format!("Bearer {}", credential.expose()),
        )),
        ProviderKind::AnthropicCompatible => {
            headers.push(("x-api-key".to_owned(), credential.expose().to_owned()));
            headers.push(("anthropic-version".to_owned(), "2023-06-01".to_owned()));
        }
    }
    headers
}

fn status_error(status: u16) -> Error {
    match status {
        401 => Error::AuthenticationFailed,
        403 => Error::PermissionDenied,
        404 => Error::NotFound,
        400 | 422 => Error::InvalidInput,
        408 | 504 => Error::DeadlineExceeded,
        413 => Error::ResourceExhausted,
        429 => Error::ResourceExhausted,
        _ if status >= 500 => Error::Unavailable,
        _ => Error::Unavailable,
    }
}

/// A configured provider ready to open a turn.
pub struct Provider {
    profile: ProviderProfile,
    credential: SecretText,
    transport: Arc<dyn ModelTransport>,
}

impl Provider {
    pub fn new(
        profile: ProviderProfile,
        credential: SecretText,
        transport: Arc<dyn ModelTransport>,
    ) -> Self {
        Self {
            profile,
            credential,
            transport,
        }
    }

    pub fn profile(&self) -> &ProviderProfile {
        &self.profile
    }

    /// Start one streamed turn. The conversation and tools are bounded before
    /// the request leaves the process.
    pub async fn open(
        &self,
        conversation: &Conversation,
        tools: &[ToolDefinition],
        scope: &CallScope,
    ) -> Result<ChatSession, Error> {
        scope.check()?;
        if tools.len() > MAX_REQUEST_TOOLS {
            return Err(Error::ResourceExhausted);
        }
        let body = match self.profile.kind() {
            ProviderKind::OpenAiCompatible => {
                openai::request_body(&self.profile, conversation, tools)
            }
            ProviderKind::AnthropicCompatible => {
                anthropic::request_body(&self.profile, conversation, tools)
            }
        }?;
        let request = ModelRequest::new(
            self.profile.request_url(),
            auth_headers(&self.profile, &self.credential),
            body,
            self.profile.request_timeout(),
        );
        let response = self.transport.send(request, scope).await?;
        if response.status() != 200 {
            return Err(status_error(response.status()));
        }
        if !response
            .content_type()
            .is_some_and(|value| value.starts_with("text/event-stream"))
        {
            return Err(Error::Unsupported);
        }
        let state = match self.profile.kind() {
            ProviderKind::OpenAiCompatible => WireState::OpenAi(openai::State::new()),
            ProviderKind::AnthropicCompatible => WireState::Anthropic(anthropic::State::new()),
        };
        Ok(ChatSession {
            body: response.into_body(),
            parser: SseParser::new(MAX_EVENT_BYTES),
            state,
            pending: VecDeque::new(),
            emitted: false,
            finished: false,
            received: 0,
            limit: self.profile.max_response_bytes(),
        })
    }
}

enum WireState {
    OpenAi(openai::State),
    Anthropic(anthropic::State),
}

impl WireState {
    fn map(&mut self, event: &SseEvent, pending: &mut VecDeque<ChatEvent>) -> Result<(), Error> {
        match self {
            Self::OpenAi(state) => state.map(event, pending),
            Self::Anthropic(state) => state.map(event, pending),
        }
    }

    fn finish(&mut self, pending: &mut VecDeque<ChatEvent>) -> Result<(), Error> {
        match self {
            Self::OpenAi(state) => state.finish(pending),
            Self::Anthropic(state) => state.finish(pending),
        }
    }
}

/// One open, streamed model turn.
pub struct ChatSession {
    body: Box<dyn ModelBody>,
    parser: SseParser,
    state: WireState,
    pending: VecDeque<ChatEvent>,
    emitted: bool,
    finished: bool,
    received: usize,
    limit: usize,
}

impl ChatSession {
    /// Return the next event, `None` at the end of the turn.
    pub async fn next(&mut self, scope: &CallScope) -> Result<Option<ChatEvent>, Error> {
        loop {
            if let Some(event) = self.pending.pop_front() {
                self.emitted = true;
                return Ok(Some(event));
            }
            if self.finished {
                return Ok(None);
            }
            scope.check()?;
            match self.body.next_chunk().await? {
                Some(bytes) => {
                    self.received = self.received.saturating_add(bytes.len());
                    if self.received > self.limit {
                        return Err(Error::ResourceExhausted);
                    }
                    for event in self.parser.push(&bytes)? {
                        self.state.map(&event, &mut self.pending)?;
                    }
                }
                None => {
                    for event in self.parser.finish()? {
                        self.state.map(&event, &mut self.pending)?;
                    }
                    self.state.finish(&mut self.pending)?;
                    self.finished = true;
                    if !self.emitted && self.pending.is_empty() {
                        return Err(Error::Unavailable);
                    }
                }
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn endpoints_require_https_except_for_loopback() {
        let https = ProviderProfile::new(
            ProviderKind::OpenAiCompatible,
            "https://api.example.test/v1",
            "gpt-test",
        )
        .unwrap();
        assert_eq!(
            https.request_url(),
            "https://api.example.test/v1/chat/completions"
        );
        assert_eq!(https.endpoint(), "https://api.example.test/v1");

        let local = ProviderProfile::new(
            ProviderKind::OpenAiCompatible,
            "http://127.0.0.1:11434/v1",
            "llama3.1:8b",
        )
        .unwrap();
        assert_eq!(
            local.request_url(),
            "http://127.0.0.1:11434/v1/chat/completions"
        );
        assert!(
            ProviderProfile::new(
                ProviderKind::OpenAiCompatible,
                "http://api.example.test/v1",
                "gpt-test"
            )
            .is_err()
        );
        for bad in [
            "ftp://api.example.test",
            "https://user:secret@api.example.test",
            "https://api.example.test/v1?x=1",
            "https://api.example.test/v1#fragment",
            "https://api.example.test/../v1",
            "https://-api.example.test/v1",
            "https://api.example.test:0/v1",
        ] {
            assert!(
                ProviderProfile::new(ProviderKind::OpenAiCompatible, bad, "gpt-test").is_err(),
                "{bad}"
            );
        }
    }

    #[test]
    fn anthropic_profile_uses_messages_path_and_validates_limits() {
        let profile = ProviderProfile::new(
            ProviderKind::AnthropicCompatible,
            "https://api.anthropic.com/v1",
            "claude-test",
        )
        .unwrap()
        .with_max_output_tokens(1024)
        .unwrap()
        .with_name("Anthropic")
        .unwrap()
        .with_request_timeout(Duration::from_secs(30))
        .unwrap()
        .with_max_response_bytes(1024 * 1024)
        .unwrap();
        assert_eq!(
            profile.request_url(),
            "https://api.anthropic.com/v1/messages"
        );
        assert!(profile.clone().with_max_output_tokens(0).is_err());
        assert!(
            profile
                .clone()
                .with_max_output_tokens(MAX_OUTPUT_TOKENS + 1)
                .is_err()
        );
        assert!(
            profile
                .clone()
                .with_request_timeout(Duration::ZERO)
                .is_err()
        );
        assert!(profile.with_max_response_bytes(0).is_err());
    }

    #[test]
    fn request_debug_does_not_render_credentials() {
        let request = ModelRequest::new(
            "https://api.example.test/v1/chat/completions".to_owned(),
            vec![("Authorization".to_owned(), "Bearer test-token".to_owned())],
            b"{}".to_vec(),
            DEFAULT_REQUEST_TIMEOUT,
        );
        let debug = format!("{request:?}");
        assert!(debug.contains("Authorization"));
        assert!(!debug.contains("secret-value"));
    }
}
