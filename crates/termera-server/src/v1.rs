// SPDX-License-Identifier: GPL-3.0-only

use termera_core::{
    Application, AvailableConnection,
    domain::{
        Capability, ConnectionTarget, Error, Owner, RequestContext, SessionEvent, SessionState,
    },
};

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

pub struct Service<'a> {
    app: &'a Application,
}

impl<'a> Service<'a> {
    pub const fn new(app: &'a Application) -> Self {
        Self { app }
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
        Ok(Session {
            id: session.id.to_string(),
            connection_id: session.connection_id.to_string(),
            capability: capability_name(session.capability),
            state: session.state.into(),
        })
    }
}

impl From<AvailableConnection> for Connection {
    fn from(connection: AvailableConnection) -> Self {
        let profile = connection.profile;
        let protocol = match profile.target() {
            ConnectionTarget::LocalShell => "local_shell",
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
