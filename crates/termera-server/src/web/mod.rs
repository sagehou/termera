// SPDX-License-Identifier: GPL-3.0-only

mod chat;
#[cfg(any(feature = "web-proof", test))]
pub mod fixture;
mod lease;
mod stream;
#[cfg(test)]
mod tests;
#[cfg(feature = "web-service")]
pub(crate) mod workstation;

use std::{
    collections::BTreeMap,
    env,
    future::{Future, IntoFuture},
    io::{self, Write},
    net::SocketAddr,
    path::PathBuf,
    sync::{
        Arc, Mutex,
        atomic::{AtomicU64, Ordering},
    },
    time::{Duration, Instant, SystemTime, UNIX_EPOCH},
};

use axum::{
    Json, Router,
    body::Bytes,
    extract::{DefaultBodyLimit, Path, State, WebSocketUpgrade, rejection::BytesRejection},
    http::{HeaderMap, HeaderValue, StatusCode, Uri, header},
    middleware::{self, Next},
    response::{IntoResponse, Response},
    routing::{delete, get, post},
};
use sha2::{Digest, Sha256};
use subtle::ConstantTimeEq;
use termera_core::{
    Application,
    domain::{Error, Owner, RequestContext, SessionId, SessionState, Store},
};
use termera_session::{MAX_SESSIONS, SessionManager};
use tokio::{net::TcpListener, sync::Semaphore, time::timeout};
use tokio_util::{sync::CancellationToken, task::TaskTracker};
use tower_http::services::{ServeDir, ServeFile};

use self::lease::Lease;
use crate::{
    assistant::{Assistant, AssistantConfig},
    v1,
};

pub(crate) const HTTP_TIMEOUT: Duration = Duration::from_secs(5);
const RECONNECT_GRACE: Duration = Duration::from_secs(10);
const MAX_SESSIONS_PER_OWNER: usize = 8;
const SUBPROTOCOL: &str = "termera.v1";
const AUTH_PROTOCOL_PREFIX: &str = "termera.auth.";

pub(crate) type Credentials = BTreeMap<Owner, [u8; 32]>;

pub(crate) struct Listener {
    pub(crate) bind: SocketAddr,
    pub(crate) origin: HeaderValue,
    bundle: PathBuf,
}

impl Listener {
    pub(crate) fn from_env() -> Result<Self, Box<dyn std::error::Error>> {
        let bind = match env::var("TERMERA_WEB_BIND") {
            Ok(value) => value.parse()?,
            Err(env::VarError::NotPresent) => SocketAddr::from(([127, 0, 0, 1], 8080)),
            Err(error) => return Err(error.into()),
        };
        let origin = match env::var("TERMERA_WEB_ORIGIN") {
            Ok(origin) => origin,
            Err(env::VarError::NotPresent) if bind.ip().is_loopback() => format!("http://{bind}"),
            Err(_) => {
                return Err(
                    invalid_config("set TERMERA_WEB_ORIGIN to the public browser origin").into(),
                );
            }
        };
        Ok(Self {
            bind,
            origin: parse_origin(&origin)?,
            bundle: env::var_os("TERMERA_WEB_BUNDLE")
                .map_or_else(|| PathBuf::from("proofs/i18n-web/dist"), PathBuf::from),
        })
    }
}

pub(crate) fn invalid_config(message: &'static str) -> io::Error {
    io::Error::new(io::ErrorKind::InvalidInput, message)
}

fn parse_origin(origin: &str) -> Result<HeaderValue, io::Error> {
    let invalid = || invalid_config("TERMERA_WEB_ORIGIN must be an absolute HTTP or HTTPS origin");
    let uri: Uri = origin.parse().map_err(|_| invalid())?;
    let scheme = uri
        .scheme_str()
        .filter(|scheme| matches!(*scheme, "http" | "https"))
        .ok_or_else(invalid)?;
    let authority = uri
        .authority()
        .filter(|authority| !authority.as_str().contains('@'))
        .ok_or_else(invalid)?;
    let canonical = format!("{scheme}://{authority}");
    if origin != canonical {
        return Err(invalid());
    }
    HeaderValue::from_str(origin).map_err(|_| invalid())
}

fn token_digest(token: &str) -> Option<[u8; 32]> {
    (token.len() == 64 && token.bytes().all(|byte| byte.is_ascii_hexdigit()))
        .then(|| Sha256::digest(token.as_bytes()).into())
}

pub(crate) fn decode_digest(digest: &str) -> Option<[u8; 32]> {
    if digest.len() != 64 || !digest.bytes().all(|byte| byte.is_ascii_hexdigit()) {
        return None;
    }
    let mut bytes = [0; 32];
    for (index, byte) in bytes.iter_mut().enumerate() {
        *byte = u8::from_str_radix(&digest[index * 2..index * 2 + 2], 16).ok()?;
    }
    Some(bytes)
}

pub(crate) struct Web {
    #[cfg(feature = "web-service")]
    pub(crate) workstation: Option<workstation::Workstation>,
    app: Application,
    assistant: Arc<Assistant>,
    sessions: Arc<SessionManager>,
    leases: Mutex<BTreeMap<SessionId, Arc<Lease>>>,
    stop: CancellationToken,
    tasks: TaskTracker,
    origin: HeaderValue,
    credentials: Credentials,
    owner_slots: BTreeMap<Owner, Arc<Semaphore>>,
    id_prefix: String,
    audit_sequence: Option<AtomicU64>,
}

impl Web {
    pub(crate) fn new(
        origin: HeaderValue,
        credentials: Credentials,
        store: Arc<dyn Store>,
        sessions: Arc<SessionManager>,
        production: bool,
    ) -> Result<Self, io::Error> {
        let mut instance = [0; 16];
        getrandom::fill(&mut instance)
            .map_err(|_| io::Error::other("cannot create a Web instance ID"))?;
        let owner_slots = if production {
            credentials
                .keys()
                .map(|owner| (*owner, Arc::new(Semaphore::new(MAX_SESSIONS_PER_OWNER))))
                .collect()
        } else {
            BTreeMap::new()
        };
        Ok(Self {
            #[cfg(feature = "web-service")]
            workstation: None,
            app: Application::new(store, sessions.clone()),
            assistant: Arc::new(Assistant::new(AssistantConfig::default())),
            sessions,
            leases: Mutex::default(),
            stop: CancellationToken::new(),
            tasks: TaskTracker::new(),
            origin,
            credentials,
            owner_slots,
            id_prefix: format!("{:032x}-", u128::from_be_bytes(instance)),
            audit_sequence: production.then(|| AtomicU64::new(0)),
        })
    }

    #[cfg(feature = "web-service")]
    pub(crate) fn assistant(&self) -> &Arc<Assistant> {
        &self.assistant
    }

    #[cfg(feature = "web-service")]
    pub(crate) fn owners(&self) -> Vec<Owner> {
        self.credentials.keys().copied().collect()
    }

    fn owner(&self, token: Option<&str>) -> Result<Owner, ApiError> {
        let digest = token.and_then(token_digest).ok_or(ApiError::UNAUTHORIZED)?;
        let owner = self
            .credentials
            .iter()
            .find_map(|(owner, expected)| bool::from(digest.ct_eq(expected)).then_some(*owner))
            .ok_or(ApiError::UNAUTHORIZED)?;
        #[cfg(feature = "web-service")]
        if let Some(service) = &self.workstation {
            service.access(owner)?;
        }
        Ok(owner)
    }

    fn http_owner(&self, headers: &HeaderMap) -> Result<Owner, ApiError> {
        if let Some(origin) = headers.get(header::ORIGIN)
            && origin != self.origin
        {
            return Err(Error::PermissionDenied.into());
        }
        let token = headers
            .get(header::AUTHORIZATION)
            .and_then(|value| value.to_str().ok())
            .and_then(|value| value.split_once(' '))
            .filter(|(scheme, _)| scheme.eq_ignore_ascii_case("bearer"))
            .map(|(_, token)| token);
        self.owner(token)
    }

    fn audit(
        &self,
        event: &'static str,
        owner: Option<Owner>,
        session: Option<&str>,
        outcome: &'static str,
    ) {
        let Some(sequence) = &self.audit_sequence else {
            return;
        };
        let timestamp = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .unwrap_or_default();
        let sequence = sequence.fetch_add(1, Ordering::Relaxed);
        let entry = serde_json::json!({
            "time_unix_ms": timestamp.as_millis() as u64,
            "event_id": format!("{}{sequence}", self.id_prefix),
            "event": event,
            "tenant_id": owner.map(|owner| owner.tenant_id.to_string()),
            "user_id": owner.map(|owner| owner.user_id.to_string()),
            "session_id": session,
            "outcome": outcome
        });
        let _ = writeln!(io::stderr().lock(), "{entry}");
    }

    fn record_denial(&self, event: &'static str, owner: Option<Owner>, error: &ApiError) {
        self.audit(event, owner, None, error.1);
    }

    fn record_v1_denial(
        &self,
        event: &'static str,
        owner: Option<Owner>,
        error: &v1::ErrorResponse,
    ) {
        self.audit(event, owner, None, error.code);
    }

    fn request<'a>(
        &self,
        owner: Owner,
        cancelled: &'a (dyn Fn() -> bool + Sync),
    ) -> RequestContext<'a> {
        RequestContext::new(owner, Instant::now() + HTTP_TIMEOUT, cancelled)
    }

    fn lookup(&self, owner: Owner, wire_id: &str) -> Result<(SessionId, Arc<Lease>), ApiError> {
        let id = wire_id
            .strip_prefix(&self.id_prefix)
            .and_then(|value| value.parse().ok())
            .ok_or(Error::NotFound)?;
        let leases = self.leases.lock().map_err(|_| Error::Internal)?;
        let lease = leases
            .get(&id)
            .filter(|lease| lease.owner == owner)
            .ok_or(Error::NotFound)?;
        Ok((id, lease.clone()))
    }

    async fn open(
        self: &Arc<Self>,
        owner: Owner,
        input: v1::OpenSession<'_>,
    ) -> Result<v1::Session, ApiError> {
        let slot = self
            .owner_slots
            .get(&owner)
            .map(|slots| slots.clone().try_acquire_owned())
            .transpose()
            .map_err(|_| Error::ResourceExhausted)?;
        let cancelled = || self.stop.is_cancelled();
        let mut session = v1::Service::new(&self.app)
            .open_session(self.request(owner, &cancelled), input)
            .await?;
        let id = session.id.parse()?;
        let lease = Arc::new(Lease::new(owner, RECONNECT_GRACE));
        #[cfg(feature = "web-service")]
        if let Some(service) = &self.workstation
            && service.access(owner).is_err()
        {
            self.sessions.close(owner, id).await?;
            return Err(ApiError::UNAUTHORIZED);
        }
        let registered = self
            .leases
            .lock()
            .map(|mut leases| {
                if leases.len() >= MAX_SESSIONS {
                    return false;
                }
                leases.insert(id, lease.clone());
                true
            })
            .unwrap_or(false);
        if !registered {
            self.sessions.close(owner, id).await?;
            return Err(Error::ResourceExhausted.into());
        }

        session.id = format!("{}{id}", self.id_prefix);
        #[cfg(feature = "web-service")]
        if let Some(service) = &self.workstation
            && service.access(owner).is_err()
        {
            lease.close();
        }
        let wire_id = session.id.clone();
        let web = self.clone();
        self.tasks.spawn(async move {
            let _slot = slot;
            tokio::select! {
                _ = web.stop.cancelled() => lease.close(),
                _ = lease.expire() => {},
            }
            let _ = web.assistant.close_chat(owner, id, None);
            let outcome = web
                .sessions
                .close(owner, id)
                .await
                .map_or_else(Error::code, |_| "closed");
            if let Ok(mut leases) = web.leases.lock() {
                leases.remove(&id);
            }
            lease.finished.cancel();
            web.audit("session.reclaim", Some(owner), Some(&wire_id), outcome);
        });
        Ok(session)
    }
}

#[derive(Debug)]
struct ApiError(StatusCode, &'static str);

impl ApiError {
    const UNAUTHORIZED: Self = Self(StatusCode::UNAUTHORIZED, "unauthorized");
}

impl From<Error> for ApiError {
    fn from(error: Error) -> Self {
        v1::ErrorResponse::from(error).into()
    }
}

impl From<v1::ErrorResponse> for ApiError {
    fn from(error: v1::ErrorResponse) -> Self {
        let status = match error.code {
            "invalid_input" => StatusCode::BAD_REQUEST,
            "not_found" => StatusCode::NOT_FOUND,
            "conflict" => StatusCode::CONFLICT,
            "permission_denied"
            | "ssh_host_key_changed"
            | "ssh_host_unknown"
            | "authentication_failed" => StatusCode::FORBIDDEN,
            "source_changed" => StatusCode::CONFLICT,
            "unsupported" => StatusCode::UNPROCESSABLE_ENTITY,
            "resource_exhausted" => StatusCode::TOO_MANY_REQUESTS,
            "deadline_exceeded" => StatusCode::GATEWAY_TIMEOUT,
            "cancelled" | "unavailable" => StatusCode::SERVICE_UNAVAILABLE,
            _ => StatusCode::INTERNAL_SERVER_ERROR,
        };
        Self(status, error.code)
    }
}

impl IntoResponse for ApiError {
    fn into_response(self) -> Response {
        let mut response = (self.0, Json(v1::ErrorResponse { code: self.1 })).into_response();
        if self.0 == StatusCode::UNAUTHORIZED {
            response
                .headers_mut()
                .insert(header::WWW_AUTHENTICATE, HeaderValue::from_static("Bearer"));
        }
        response
    }
}

async fn authenticate(
    State(web): State<Arc<Web>>,
    headers: HeaderMap,
) -> Result<Response, ApiError> {
    let owner = web
        .http_owner(&headers)
        .inspect_err(|error| web.record_denial("auth", None, error))?;
    web.audit("auth", Some(owner), None, "accepted");
    #[cfg(feature = "web-service")]
    if web.workstation.is_some() {
        return Ok((StatusCode::NO_CONTENT, [("x-termera-workstation", "1")]).into_response());
    }
    Ok(StatusCode::NO_CONTENT.into_response())
}

async fn connections(
    State(web): State<Arc<Web>>,
    headers: HeaderMap,
) -> Result<Json<Vec<v1::Connection>>, ApiError> {
    let owner = web
        .http_owner(&headers)
        .inspect_err(|error| web.record_denial("connections.list", None, error))?;
    let cancelled = || web.stop.is_cancelled();
    let connections = v1::Service::new(&web.app)
        .list_connections(web.request(owner, &cancelled))
        .await?;
    Ok(Json(connections))
}

async fn attachable_sessions(
    State(web): State<Arc<Web>>,
    headers: HeaderMap,
) -> Result<Json<Vec<v1::Session>>, ApiError> {
    let owner = web
        .http_owner(&headers)
        .inspect_err(|error| web.record_denial("sessions.list", None, error))?;
    let ids: Vec<_> = web
        .leases
        .lock()
        .map_err(|_| Error::Internal)?
        .iter()
        .filter(|(_, lease)| lease.owner == owner && lease.attachable())
        .map(|(&id, _)| id)
        .collect();
    let sessions = ids
        .into_iter()
        .filter_map(|id| web.sessions.snapshot(owner, id).ok())
        .filter(|session| {
            matches!(
                session.state,
                SessionState::Created
                    | SessionState::Connecting
                    | SessionState::Active
                    | SessionState::Reconnecting
            )
        })
        .map(|session| {
            let mut wire = v1::Session::from(session);
            wire.id = format!("{}{}", web.id_prefix, wire.id);
            wire
        })
        .collect();
    Ok(Json(sessions))
}

async fn open_session(
    State(web): State<Arc<Web>>,
    headers: HeaderMap,
    bytes: Result<Bytes, BytesRejection>,
) -> Result<(StatusCode, Json<v1::Session>), ApiError> {
    let owner = web
        .http_owner(&headers)
        .inspect_err(|error| web.record_denial("session.open", None, error))?;
    if headers
        .get(header::CONTENT_TYPE)
        .and_then(|value| value.to_str().ok())
        .and_then(|value| value.split(';').next())
        != Some("application/json")
    {
        return Err(ApiError(
            StatusCode::UNSUPPORTED_MEDIA_TYPE,
            "invalid_input",
        ));
    }
    let bytes = bytes.map_err(|error| ApiError(error.status(), "invalid_input"))?;
    let input = serde_json::from_slice(&bytes).map_err(|_| Error::InvalidInput)?;
    let session = web
        .open(owner, input)
        .await
        .inspect_err(|error| web.record_denial("session.open", Some(owner), error))?;
    web.audit("session.open", Some(owner), Some(&session.id), "accepted");
    Ok((StatusCode::CREATED, Json(session)))
}

async fn close_session(
    State(web): State<Arc<Web>>,
    Path(id): Path<String>,
    headers: HeaderMap,
) -> Result<StatusCode, ApiError> {
    let owner = web
        .http_owner(&headers)
        .inspect_err(|error| web.record_denial("session.close", None, error))?;
    let (_, lease) = web
        .lookup(owner, &id)
        .inspect_err(|error| web.record_denial("session.close", Some(owner), error))?;
    lease.close();
    timeout(HTTP_TIMEOUT, lease.finished.cancelled())
        .await
        .map_err(|_| Error::DeadlineExceeded)?;
    web.audit("session.close", Some(owner), Some(&id), "closed");
    Ok(StatusCode::NO_CONTENT)
}

async fn upgrade(
    State(web): State<Arc<Web>>,
    Path(wire_id): Path<String>,
    headers: HeaderMap,
    socket: WebSocketUpgrade,
) -> Result<Response, ApiError> {
    if headers.get(header::ORIGIN) != Some(&web.origin) {
        web.audit("stream.attach", None, None, "permission_denied");
        return Err(Error::PermissionDenied.into());
    }
    let owner = web
        .owner(
            socket
                .requested_protocols()
                .filter_map(|value| value.to_str().ok())
                .find_map(|value| value.strip_prefix(AUTH_PROTOCOL_PREFIX)),
        )
        .inspect_err(|error| web.record_denial("stream.attach", None, error))?;
    let socket = socket.protocols([SUBPROTOCOL]);
    if socket.selected_protocol().is_none() {
        return Err(Error::InvalidInput.into());
    }
    let (id, lease) = web
        .lookup(owner, &wire_id)
        .inspect_err(|error| web.record_denial("stream.attach", Some(owner), error))?;
    let attachment = lease.claim()?;
    let subscription = web.sessions.subscribe(owner, id)?;
    let tracked = web.tasks.token();
    Ok(socket
        .read_buffer_size(8192)
        .write_buffer_size(0)
        .max_write_buffer_size(16384)
        .max_frame_size(termera_session::CHUNK_BYTES)
        .max_message_size(termera_session::CHUNK_BYTES)
        .on_upgrade(move |socket| async move {
            let _tracked = tracked;
            let _attachment = attachment;
            web.audit("stream.attach", Some(owner), Some(&wire_id), "accepted");
            stream::drive(socket, &web, &lease, id, &wire_id, subscription).await;
            web.audit("stream.detach", Some(owner), Some(&wire_id), "closed");
        }))
}

fn json_content(headers: &HeaderMap) -> Result<(), ApiError> {
    if headers
        .get(header::CONTENT_TYPE)
        .and_then(|value| value.to_str().ok())
        .and_then(|value| value.split(';').next())
        != Some("application/json")
    {
        return Err(ApiError(
            StatusCode::UNSUPPORTED_MEDIA_TYPE,
            "invalid_input",
        ));
    }
    Ok(())
}

async fn assistant_conversation(
    State(web): State<Arc<Web>>,
    headers: HeaderMap,
) -> Result<(StatusCode, Json<v1::AssistantConversation>), ApiError> {
    let owner = web
        .http_owner(&headers)
        .inspect_err(|error| web.record_denial("assistant.conversation", None, error))?;
    let cancelled = || web.stop.is_cancelled();
    let conversation = v1::Service::with_assistant(&web.app, web.assistant.as_ref())
        .assistant_new_conversation(web.request(owner, &cancelled))
        .await
        .inspect_err(|error| web.record_v1_denial("assistant.conversation", Some(owner), error))?;
    Ok((StatusCode::CREATED, Json(conversation)))
}

async fn assistant_start_run(
    State(web): State<Arc<Web>>,
    headers: HeaderMap,
    bytes: Result<Bytes, BytesRejection>,
) -> Result<(StatusCode, Json<v1::AssistantRun>), ApiError> {
    let owner = web
        .http_owner(&headers)
        .inspect_err(|error| web.record_denial("assistant.run", None, error))?;
    json_content(&headers)?;
    let bytes = bytes.map_err(|error| ApiError(error.status(), "invalid_input"))?;
    let input: v1::NewAssistantRun<'_> =
        serde_json::from_slice(&bytes).map_err(|_| Error::InvalidInput)?;
    let cancelled = || web.stop.is_cancelled();
    let run = v1::Service::with_assistant(&web.app, web.assistant.as_ref())
        .assistant_start_run(web.request(owner, &cancelled), input)
        .await
        .inspect_err(|error| web.record_v1_denial("assistant.run", Some(owner), error))?;
    Ok((StatusCode::ACCEPTED, Json(run)))
}

async fn assistant_run(
    State(web): State<Arc<Web>>,
    Path(run): Path<String>,
    uri: Uri,
    headers: HeaderMap,
) -> Result<Json<v1::AssistantRunState>, ApiError> {
    let owner = web
        .http_owner(&headers)
        .inspect_err(|error| web.record_denial("assistant.events", None, error))?;
    let after = after_parameter(&uri)?.to_string();
    let cancelled = || web.stop.is_cancelled();
    let state = v1::Service::with_assistant(&web.app, web.assistant.as_ref())
        .assistant_run(web.request(owner, &cancelled), &run, &after)
        .await
        .inspect_err(|error| web.record_v1_denial("assistant.events", Some(owner), error))?;
    Ok(Json(state))
}

fn after_parameter(uri: &Uri) -> Result<u64, ApiError> {
    let Some(query) = uri.query() else {
        return Ok(0);
    };
    for pair in query.split('&') {
        let (key, value) = pair.split_once('=').unwrap_or((pair, ""));
        if key == "after" {
            if value.is_empty()
                || value.len() > 20
                || !value.bytes().all(|byte| byte.is_ascii_digit())
            {
                return Err(Error::InvalidInput.into());
            }
            return value.parse().map_err(|_| Error::InvalidInput.into());
        }
    }
    Ok(0)
}

async fn assistant_cancel_run(
    State(web): State<Arc<Web>>,
    Path(run): Path<String>,
    headers: HeaderMap,
) -> Result<StatusCode, ApiError> {
    let owner = web
        .http_owner(&headers)
        .inspect_err(|error| web.record_denial("assistant.cancel", None, error))?;
    let cancelled = || web.stop.is_cancelled();
    v1::Service::with_assistant(&web.app, web.assistant.as_ref())
        .assistant_cancel(web.request(owner, &cancelled), &run)
        .await
        .inspect_err(|error| web.record_v1_denial("assistant.cancel", Some(owner), error))?;
    Ok(StatusCode::NO_CONTENT)
}

async fn assistant_decide(
    State(web): State<Arc<Web>>,
    Path(plan): Path<String>,
    headers: HeaderMap,
    bytes: Result<Bytes, BytesRejection>,
) -> Result<StatusCode, ApiError> {
    let owner = web
        .http_owner(&headers)
        .inspect_err(|error| web.record_denial("assistant.decide", None, error))?;
    json_content(&headers)?;
    let bytes = bytes.map_err(|error| ApiError(error.status(), "invalid_input"))?;
    let input: v1::AssistantApproval<'_> =
        serde_json::from_slice(&bytes).map_err(|_| Error::InvalidInput)?;
    let cancelled = || web.stop.is_cancelled();
    v1::Service::with_assistant(&web.app, web.assistant.as_ref())
        .assistant_decide(web.request(owner, &cancelled), &plan, input)
        .await
        .inspect_err(|error| web.record_v1_denial("assistant.decide", Some(owner), error))?;
    Ok(StatusCode::NO_CONTENT)
}

async fn assistant_skills(
    State(web): State<Arc<Web>>,
    headers: HeaderMap,
) -> Result<Json<Vec<v1::AssistantSkill>>, ApiError> {
    let owner = web
        .http_owner(&headers)
        .inspect_err(|error| web.record_denial("assistant.skills", None, error))?;
    let cancelled = || web.stop.is_cancelled();
    let skills = v1::Service::with_assistant(&web.app, web.assistant.as_ref())
        .assistant_skills(web.request(owner, &cancelled))
        .await
        .inspect_err(|error| web.record_v1_denial("assistant.skills", Some(owner), error))?;
    Ok(Json(skills))
}

async fn assistant_install_skill(
    State(web): State<Arc<Web>>,
    headers: HeaderMap,
    bytes: Result<Bytes, BytesRejection>,
) -> Result<StatusCode, ApiError> {
    let owner = web
        .http_owner(&headers)
        .inspect_err(|error| web.record_denial("assistant.skill.install", None, error))?;
    json_content(&headers)?;
    let bytes = bytes.map_err(|error| ApiError(error.status(), "invalid_input"))?;
    let input: v1::NewAssistantSkill<'_> =
        serde_json::from_slice(&bytes).map_err(|_| Error::InvalidInput)?;
    let cancelled = || web.stop.is_cancelled();
    v1::Service::with_assistant(&web.app, web.assistant.as_ref())
        .assistant_install_skill(web.request(owner, &cancelled), input)
        .await
        .inspect_err(|error| web.record_v1_denial("assistant.skill.install", Some(owner), error))?;
    Ok(StatusCode::NO_CONTENT)
}

fn router(web: Arc<Web>, bundle: PathBuf) -> Router {
    let origin = web.origin.to_str().expect("validated browser origin");
    let websocket_origin = if let Some(host) = origin.strip_prefix("https://") {
        format!("wss://{host}")
    } else {
        format!("ws://{}", origin.trim_start_matches("http://"))
    };
    let csp = HeaderValue::from_str(&format!(
        "default-src 'self'; style-src-elem 'self' 'unsafe-inline'; connect-src 'self' {websocket_origin}; object-src 'none'; base-uri 'none'; frame-ancestors 'none'; form-action 'self'"
    )).expect("validated content security policy");
    let api = Router::new()
        .route("/auth", post(authenticate))
        .route("/connections", get(connections))
        .route("/sessions", get(attachable_sessions).post(open_session))
        .route("/sessions/{id}", delete(close_session))
        .route("/sessions/{id}/stream", get(upgrade))
        .merge(chat::routes())
        .route("/assistant/conversations", post(assistant_conversation))
        .route(
            "/assistant/runs",
            post(assistant_start_run).layer(DefaultBodyLimit::max(65_536)),
        )
        .route("/assistant/runs/{id}", get(assistant_run))
        .route("/assistant/runs/{id}/cancel", post(assistant_cancel_run))
        .route(
            "/assistant/approvals/{id}",
            post(assistant_decide).layer(DefaultBodyLimit::max(65_536)),
        )
        .route(
            "/assistant/skills",
            get(assistant_skills)
                .post(assistant_install_skill)
                .layer(DefaultBodyLimit::max(65_536)),
        )
        .fallback(|| async { ApiError::from(Error::NotFound) })
        .layer(DefaultBodyLimit::max(4096))
        .layer(middleware::from_fn(
            |request: axum::extract::Request, next: Next| async move {
                timeout(HTTP_TIMEOUT, next.run(request))
                    .await
                    .unwrap_or_else(|_| ApiError::from(Error::DeadlineExceeded).into_response())
            },
        ));
    #[cfg(feature = "web-service")]
    let api = if web.workstation.is_some() {
        api.merge(workstation::routes())
    } else {
        api
    };
    let api = api.with_state(web);
    Router::new()
        .nest(v1::PATH_PREFIX, api)
        .route("/healthz", get(|| async { "ok\n" }))
        .route(
            "/LICENSE",
            get(|| async { include_str!("../../../../LICENSE") }),
        )
        .route(
            "/THIRD_PARTY_NOTICES.md",
            get(|| async { include_str!("../../../../THIRD_PARTY_NOTICES.md") }),
        )
        .route_service("/", ServeFile::new(bundle.join("workspace.html")))
        .nest_service(
            "/assets",
            ServeDir::new(bundle.join("assets")).append_index_html_on_directories(false),
        )
        .layer(middleware::from_fn(
            move |request: axum::extract::Request, next: Next| {
                let csp = csp.clone();
                async move {
                    let mut response = next.run(request).await;
                    let headers = response.headers_mut();
                    headers.insert(header::CACHE_CONTROL, HeaderValue::from_static("no-store"));
                    headers.insert(
                        header::X_CONTENT_TYPE_OPTIONS,
                        HeaderValue::from_static("nosniff"),
                    );
                    headers.insert(
                        header::REFERRER_POLICY,
                        HeaderValue::from_static("no-referrer"),
                    );
                    headers.insert(header::CONTENT_SECURITY_POLICY, csp);
                    response
                }
            },
        ))
}

pub(crate) async fn run(
    listener: Listener,
    web: Arc<Web>,
    shutdown: impl Future<Output = ()> + Send + 'static,
) -> Result<(), Box<dyn std::error::Error>> {
    if !listener.bundle.join("workspace.html").is_file() || !listener.bundle.join("assets").is_dir()
    {
        return Err(invalid_config("build the Svelte workspace and set TERMERA_WEB_BUNDLE").into());
    }
    let socket = TcpListener::bind(listener.bind).await?;
    eprintln!("Termera Web listening on {}", socket.local_addr()?);
    let stopped = web.stop.clone();
    let service = axum::serve(socket, router(web.clone(), listener.bundle))
        .with_graceful_shutdown(stopped.cancelled_owned())
        .into_future();
    tokio::pin!(service);
    let result = tokio::select! {
        result = &mut service => result,
        () = shutdown => {
            web.stop.cancel();
            timeout(HTTP_TIMEOUT, &mut service).await.unwrap_or_else(|_| Err(io::ErrorKind::TimedOut.into()))
        }
    };
    web.stop.cancel();
    web.tasks.close();
    web.sessions.shutdown().await?;
    timeout(HTTP_TIMEOUT, web.tasks.wait()).await?;
    result?;
    Ok(())
}
