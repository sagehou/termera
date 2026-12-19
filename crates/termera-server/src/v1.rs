// SPDX-License-Identifier: GPL-3.0-only

use termera_ai::{ConversationId, Skill, tools::ApprovalDecision};
use termera_core::{
    Application, AvailableConnection,
    domain::{
        Capability, ConnectionTarget, Error, Owner, RequestContext, SessionEvent, SessionState,
    },
};

use crate::assistant::{Assistant, ChatSession, RunRequest};

pub const PATH_PREFIX: &str = "/api/v1";

#[derive(Debug, Eq, PartialEq)]
#[cfg_attr(feature = "web-transport", derive(serde::Serialize))]
pub struct ErrorResponse {
    pub code: &'static str,
}

impl From<Error> for ErrorResponse {
    fn from(error: Error) -> Self {
        Self { code: error.code() }
    }
}

#[derive(Debug, Eq, PartialEq)]
#[cfg_attr(feature = "web-transport", derive(serde::Serialize))]
pub struct Connection {
    pub id: String,
    pub name: String,
    pub protocol: &'static str,
    pub capabilities: Vec<&'static str>,
}

#[cfg_attr(
    feature = "web-transport",
    derive(serde::Deserialize),
    serde(deny_unknown_fields)
)]
pub struct OpenSession<'a> {
    pub connection_id: &'a str,
    pub capability: &'a str,
}

#[derive(Debug, Eq, PartialEq)]
#[cfg_attr(feature = "web-transport", derive(serde::Serialize))]
pub struct Session {
    pub id: String,
    pub connection_id: String,
    pub capability: &'static str,
    pub state: State,
}

impl From<termera_core::domain::Session> for Session {
    fn from(session: termera_core::domain::Session) -> Self {
        Self {
            id: session.id.to_string(),
            connection_id: session.connection_id.to_string(),
            capability: capability_name(session.capability),
            state: session.state.into(),
        }
    }
}

#[derive(Debug, Eq, PartialEq)]
#[cfg_attr(feature = "web-transport", derive(serde::Serialize))]
pub struct State {
    pub name: &'static str,
    pub error: Option<ErrorResponse>,
}

#[derive(Debug, Eq, PartialEq)]
#[cfg_attr(feature = "web-transport", derive(serde::Serialize))]
pub struct Event {
    pub kind: &'static str,
    pub session_id: String,
    pub sequence: String,
    pub state: State,
}

impl Event {
    /// Translate an event for the authenticated subscriber.
    pub fn for_owner(owner: Owner, event: SessionEvent) -> Result<Self, ErrorResponse> {
        if event.owner != owner {
            return Err(Error::NotFound.into());
        }
        Ok(Self {
            kind: "session.state_changed",
            session_id: event.session_id.to_string(),
            sequence: event.sequence.to_string(),
            state: event.state.into(),
        })
    }
}

/// A new assistant conversation.
#[derive(Debug, Eq, PartialEq)]
#[cfg_attr(feature = "web-transport", derive(serde::Serialize))]
pub struct AssistantConversation {
    pub id: String,
}

/// A request to start an assistant run.
#[cfg_attr(
    feature = "web-transport",
    derive(serde::Deserialize),
    serde(deny_unknown_fields)
)]
pub struct NewAssistantRun<'a> {
    pub conversation: &'a str,
    pub text: &'a str,
    #[cfg_attr(feature = "web-transport", serde(default))]
    pub provider: Option<&'a str>,
    #[cfg_attr(feature = "web-transport", serde(default))]
    pub skill: Option<&'a str>,
}

/// The identifier of a started run.
#[derive(Debug, Eq, PartialEq)]
#[cfg_attr(feature = "web-transport", derive(serde::Serialize))]
pub struct AssistantRun {
    pub run: String,
}

/// The preview of a tool call waiting for consent.
#[derive(Debug, Eq, PartialEq)]
#[cfg_attr(feature = "web-transport", derive(serde::Serialize))]
pub struct AssistantPlan {
    pub id: String,
    pub tool: String,
    pub target: String,
    pub risk: &'static str,
    pub preview: String,
}

/// One assistant run event.
#[derive(Debug, Eq, PartialEq)]
#[cfg_attr(feature = "web-transport", derive(serde::Serialize))]
pub struct AssistantEvent {
    pub sequence: String,
    pub kind: &'static str,
    pub text: Option<String>,
    pub plan: Option<AssistantPlan>,
    pub code: Option<&'static str>,
}

/// A bounded snapshot of a run.
#[derive(Debug, Eq, PartialEq)]
#[cfg_attr(feature = "web-transport", derive(serde::Serialize))]
pub struct AssistantRunState {
    pub events: Vec<AssistantEvent>,
    pub next: String,
    pub finished: bool,
    pub cancelled: bool,
    pub truncated: bool,
}

/// An operator decision for one plan.
#[cfg_attr(
    feature = "web-transport",
    derive(serde::Deserialize),
    serde(deny_unknown_fields)
)]
pub struct AssistantApproval<'a> {
    pub approve: bool,
    #[cfg_attr(feature = "web-transport", serde(default))]
    pub reason: Option<&'a str>,
}

/// One installed Skill.
#[derive(Debug, Eq, PartialEq)]
#[cfg_attr(feature = "web-transport", derive(serde::Serialize))]
pub struct AssistantSkill {
    pub id: String,
    pub name: String,
    pub description: String,
    pub tools: Vec<String>,
}

/// A Skill to install for the caller.
#[cfg_attr(
    feature = "web-transport",
    derive(serde::Deserialize),
    serde(deny_unknown_fields)
)]
pub struct NewAssistantSkill<'a> {
    pub id: &'a str,
    pub name: &'a str,
    pub instructions: &'a str,
    #[cfg_attr(feature = "web-transport", serde(default))]
    pub tools: Vec<&'a str>,
}

pub struct Service<'a> {
    app: &'a Application,
    assistant: Option<&'a Assistant>,
    binding: Option<ChatSession>,
}

impl<'a> Service<'a> {
    pub const fn new(app: &'a Application) -> Self {
        Self {
            app,
            assistant: None,
            binding: None,
        }
    }

    /// Add the AI assistant service to the transport mapping.
    pub const fn with_assistant(app: &'a Application, assistant: &'a Assistant) -> Self {
        Self {
            app,
            assistant: Some(assistant),
            binding: None,
        }
    }

    #[cfg(any(feature = "web-service", feature = "web-proof"))]
    pub(crate) const fn bound_to(mut self, session: ChatSession) -> Self {
        self.binding = Some(session);
        self
    }

    fn assistant(&self) -> Result<&'a Assistant, ErrorResponse> {
        self.assistant.ok_or(Error::Unsupported.into())
    }

    /// The transport builds the request context after authenticating the caller.
    pub async fn list_connections(
        &self,
        request: RequestContext<'_>,
    ) -> Result<Vec<Connection>, ErrorResponse> {
        Ok(self
            .app
            .list_connections(request)
            .await?
            .into_iter()
            .map(Connection::from)
            .collect())
    }

    pub async fn open_session(
        &self,
        request: RequestContext<'_>,
        input: OpenSession<'_>,
    ) -> Result<Session, ErrorResponse> {
        let connection_id = input
            .connection_id
            .parse::<termera_core::domain::ConnectionId>()?;
        let capability = match input.capability {
            "terminal" => Capability::Terminal,
            "file_transfer" => Capability::FileTransfer,
            "remote_desktop" => Capability::RemoteDesktop,
            _ => return Err(Error::Unsupported.into()),
        };
        let session = self
            .app
            .open_session(request, connection_id, capability)
            .await?;
        Ok(session.into())
    }

    pub async fn assistant_new_conversation(
        &self,
        request: RequestContext<'_>,
    ) -> Result<AssistantConversation, ErrorResponse> {
        request.check()?;
        let id = self.assistant()?.create_conversation(request.owner())?;
        Ok(AssistantConversation { id: id.to_string() })
    }

    pub async fn assistant_start_run(
        &self,
        request: RequestContext<'_>,
        input: NewAssistantRun<'_>,
    ) -> Result<AssistantRun, ErrorResponse> {
        self.start_with_model(request, input, None).await
    }

    pub(crate) async fn start_with_model(
        &self,
        request: RequestContext<'_>,
        input: NewAssistantRun<'_>,
        model: Option<&str>,
    ) -> Result<AssistantRun, ErrorResponse> {
        request.check()?;
        let conversation = parse_conversation(input.conversation)?;
        let run = self.assistant()?.start_scoped_run(
            request.owner(),
            RunRequest {
                conversation,
                provider: input.provider.unwrap_or("default").to_owned(),
                skill: input.skill.map(str::to_owned),
                text: input.text.to_owned(),
            },
            self.binding,
            model,
        )?;
        Ok(AssistantRun {
            run: run.to_string(),
        })
    }

    pub async fn assistant_run(
        &self,
        request: RequestContext<'_>,
        run: &str,
        after: &str,
    ) -> Result<AssistantRunState, ErrorResponse> {
        request.check()?;
        let run = parse_u64(run)?;
        let after = parse_u64(after)?;
        let snapshot =
            self.assistant()?
                .scoped_events(request.owner(), run, after, self.binding)?;
        let events = snapshot
            .events()
            .iter()
            .map(|event| match event.kind() {
                crate::assistant::AssistantEventKind::Text(text) => AssistantEvent {
                    sequence: event.sequence().to_string(),
                    kind: "text",
                    text: Some(text.clone()),
                    plan: None,
                    code: None,
                },
                crate::assistant::AssistantEventKind::ApprovalRequired(plan) => AssistantEvent {
                    sequence: event.sequence().to_string(),
                    kind: "approval",
                    text: None,
                    plan: Some(AssistantPlan {
                        id: plan.id().to_string(),
                        tool: plan.tool().to_owned(),
                        target: plan.target().display(),
                        risk: plan.risk().code(),
                        preview: plan.preview().to_owned(),
                    }),
                    code: None,
                },
                crate::assistant::AssistantEventKind::Usage(_) => AssistantEvent {
                    sequence: event.sequence().to_string(),
                    kind: "usage",
                    text: None,
                    plan: None,
                    code: None,
                },
                crate::assistant::AssistantEventKind::Completed(reply) => AssistantEvent {
                    sequence: event.sequence().to_string(),
                    kind: "completed",
                    text: Some(reply.text().to_owned()),
                    plan: None,
                    code: None,
                },
                crate::assistant::AssistantEventKind::Failed(code) => AssistantEvent {
                    sequence: event.sequence().to_string(),
                    kind: "failed",
                    text: None,
                    plan: None,
                    code: Some(code),
                },
            })
            .collect();
        Ok(AssistantRunState {
            events,
            next: snapshot.next_sequence().to_string(),
            finished: snapshot.finished(),
            cancelled: snapshot.cancelled(),
            truncated: snapshot.truncated(),
        })
    }

    pub async fn assistant_decide(
        &self,
        request: RequestContext<'_>,
        plan: &str,
        input: AssistantApproval<'_>,
    ) -> Result<(), ErrorResponse> {
        request.check()?;
        let plan = parse_u64(plan)?;
        let decision = if input.approve {
            ApprovalDecision::Approve
        } else {
            ApprovalDecision::deny(input.reason.unwrap_or("operator denied the request"))
        };
        self.assistant()?.decide(request.owner(), plan, decision)?;
        Ok(())
    }

    pub async fn assistant_cancel(
        &self,
        request: RequestContext<'_>,
        run: &str,
    ) -> Result<(), ErrorResponse> {
        request.check()?;
        self.assistant()?
            .cancel_scoped_run(request.owner(), parse_u64(run)?, self.binding)?;
        Ok(())
    }

    pub async fn assistant_skills(
        &self,
        request: RequestContext<'_>,
    ) -> Result<Vec<AssistantSkill>, ErrorResponse> {
        request.check()?;
        Ok(self
            .assistant()?
            .skills(request.owner())
            .into_iter()
            .map(|skill| AssistantSkill {
                id: skill.id().as_str().to_owned(),
                name: skill.name().to_owned(),
                description: skill.description().to_owned(),
                tools: skill
                    .allowed_tools()
                    .map(|tool| tool.as_str().to_owned())
                    .collect(),
            })
            .collect())
    }

    pub async fn assistant_install_skill(
        &self,
        request: RequestContext<'_>,
        input: NewAssistantSkill<'_>,
    ) -> Result<(), ErrorResponse> {
        request.check()?;
        let skill = Skill::new(input.id, input.name, input.instructions)?
            .with_allowed_tools(&input.tools)?;
        self.assistant()?.install_skill(request.owner(), skill)?;
        Ok(())
    }
}

fn parse_u64(text: &str) -> Result<u64, ErrorResponse> {
    if text.is_empty() || text.len() > 20 || !text.bytes().all(|byte| byte.is_ascii_digit()) {
        return Err(Error::InvalidInput.into());
    }
    text.parse::<u64>().map_err(|_| Error::InvalidInput.into())
}

pub(crate) fn parse_conversation(text: &str) -> Result<ConversationId, ErrorResponse> {
    ConversationId::new(parse_u64(text)?).map_err(Into::into)
}

impl From<AvailableConnection> for Connection {
    fn from(connection: AvailableConnection) -> Self {
        let profile = connection.profile;
        let protocol = match profile.target() {
            ConnectionTarget::LocalShell { .. } => "local_shell",
            ConnectionTarget::Ssh { .. } => "ssh",
            ConnectionTarget::Vnc { .. } => "vnc",
            ConnectionTarget::Rdp { .. } => "rdp",
            ConnectionTarget::Spice { .. } => "spice",
            ConnectionTarget::X11 { .. } => "x11",
            ConnectionTarget::Ftp {
                explicit_tls: true, ..
            } => "ftps",
            ConnectionTarget::Ftp { .. } => "ftp",
            ConnectionTarget::WebDav { .. } => "webdav",
            ConnectionTarget::S3 { .. } => "s3",
        };
        Self {
            id: profile.id().to_string(),
            name: profile.name().to_owned(),
            protocol,
            capabilities: connection
                .capabilities
                .into_iter()
                .map(capability_name)
                .collect(),
        }
    }
}

impl From<SessionState> for State {
    fn from(state: SessionState) -> Self {
        let (name, error) = match state {
            SessionState::Created => ("created", None),
            SessionState::Connecting => ("connecting", None),
            SessionState::Active => ("active", None),
            SessionState::Reconnecting => ("reconnecting", None),
            SessionState::Closing => ("closing", None),
            SessionState::Closed => ("closed", None),
            SessionState::Failed(error) => ("failed", Some(error.into())),
        };
        Self { name, error }
    }
}

fn capability_name(capability: Capability) -> &'static str {
    match capability {
        Capability::Terminal => "terminal",
        Capability::FileTransfer => "file_transfer",
        Capability::RemoteDesktop => "remote_desktop",
    }
}
