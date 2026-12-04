// SPDX-License-Identifier: GPL-3.0-only

mod fixture;
mod lease;
mod stream;
#[cfg(test)]
mod tests;

use std::{
    collections::BTreeMap,
    env,
    future::{Future, IntoFuture},
    io::{self, Read},
    net::SocketAddr,
    path::PathBuf,
    sync::{Arc, Mutex},
    time::{Duration, Instant},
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
    domain::{Error, Owner, RequestContext, SessionId, TenantId, UserId},
};
use termera_session::{MAX_SESSIONS, SessionManager, SessionPolicy};
use tokio::{net::TcpListener, runtime::Handle, time::timeout};
use tokio_util::{sync::CancellationToken, task::TaskTracker};
use tower_http::services::{ServeDir, ServeFile};

use self::lease::Lease;
use crate::v1;

const HTTP_TIMEOUT: Duration = Duration::from_secs(5);
const RECONNECT_GRACE: Duration = Duration::from_secs(10);
const SUBPROTOCOL: &str = "termera.v1";
const AUTH_PROTOCOL_PREFIX: &str = "termera.auth.";

type Credentials = BTreeMap<Owner, [u8; 32]>;

pub struct Config {
    bind: SocketAddr,
    origin: HeaderValue,
    bundle: PathBuf,
    credentials: Credentials,
}

impl Config {
    pub fn from_env() -> Result<Self, Box<dyn std::error::Error>> {
        let bind: SocketAddr = match env::var("TERMERA_WEB_BIND") {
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
        let secret_file = PathBuf::from(
            env::var_os("TERMERA_WEB_TOKEN_DIGEST_FILE")
                .ok_or_else(|| invalid_config("set TERMERA_WEB_TOKEN_DIGEST_FILE"))?,
        );
        let file = std::fs::File::open(secret_file)?;
        if !file.metadata()?.is_file() {
            return Err(
                invalid_config("the proof token digest file must be a regular file").into(),
            );
        }
        let mut contents = String::new();
        file.take(67).read_to_string(&mut contents)?;
        let digest = if contents.len() <= 66 {
            decode_digest(contents.trim_end_matches(['\r', '\n']))
        } else {
            None
        }
        .ok_or_else(|| {
            invalid_config("the SHA-256 token digest must contain 64 hexadecimal characters")
        })?;
        let owner = Owner {
            tenant_id: TenantId::new(1)?,
            user_id: UserId::new(1)?,
        };
        Ok(Self {
            bind,
            origin: parse_origin(&origin)?,
            bundle: env::var_os("TERMERA_WEB_BUNDLE")
                .map_or_else(|| PathBuf::from("proofs/i18n-web/dist"), PathBuf::from),
            credentials: [(owner, digest)].into(),
        })
    }
}

fn invalid_config(message: &'static str) -> io::Error {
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

fn decode_digest(digest: &str) -> Option<[u8; 32]> {
    if digest.len() != 64 || !digest.bytes().all(|byte| byte.is_ascii_hexdigit()) {
        return None;
    }
    let mut bytes = [0; 32];
    for (index, byte) in bytes.iter_mut().enumerate() {
        *byte = u8::from_str_radix(&digest[index * 2..index * 2 + 2], 16).ok()?;
    }
    Some(bytes)
}

struct Proof {
    app: Application,
    sessions: Arc<SessionManager>,
    leases: Mutex<BTreeMap<SessionId, Arc<Lease>>>,
    stop: CancellationToken,
    tasks: TaskTracker,
    origin: HeaderValue,
    credentials: Credentials,
    id_prefix: String,
}

impl Proof {
    fn new(
        origin: HeaderValue,
        credentials: Credentials,
    ) -> Result<Self, Box<dyn std::error::Error>> {
        let store = Arc::new(fixture::Profiles::new(credentials.keys().copied())?);
        let sessions = Arc::new(SessionManager::new(
            Handle::current(),
            Arc::new(fixture::Echo),
            SessionPolicy {
                max_retries: 0,
                ..Default::default()
            },
        ));
        let mut instance = [0; 16];
        getrandom::fill(&mut instance)
            .map_err(|_| io::Error::other("cannot create a Web proof instance ID"))?;
        Ok(Self {
            app: Application::new(store, sessions.clone()),
            sessions,
            leases: Mutex::default(),
            stop: CancellationToken::new(),
            tasks: TaskTracker::new(),
            origin,
            credentials,
            id_prefix: format!("{:032x}-", u128::from_be_bytes(instance)),
        })
    }

    fn owner(&self, token: Option<&str>) -> Result<Owner, ApiError> {
        let digest = token.and_then(token_digest).ok_or(ApiError::UNAUTHORIZED)?;
        self.credentials
            .iter()
            .find_map(|(owner, expected)| bool::from(digest.ct_eq(expected)).then_some(*owner))
            .ok_or(ApiError::UNAUTHORIZED)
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
        let cancelled = || self.stop.is_cancelled();
        let mut session = v1::Service::new(&self.app)
            .open_session(self.request(owner, &cancelled), input)
            .await?;
        let id = session.id.parse()?;
        let lease = Arc::new(Lease::new(owner, RECONNECT_GRACE));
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

        let proof = self.clone();
        self.tasks.spawn(async move {
            tokio::select! {
                _ = proof.stop.cancelled() => lease.close(),
                _ = lease.expire() => {},
            }
            let _ = proof.sessions.close(owner, id).await;
            if let Ok(mut leases) = proof.leases.lock() {
                leases.remove(&id);
            }
            lease.finished.cancel();
        });
        session.id = format!("{}{id}", self.id_prefix);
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
            "permission_denied" => StatusCode::FORBIDDEN,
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
    State(proof): State<Arc<Proof>>,
    headers: HeaderMap,
) -> Result<StatusCode, ApiError> {
    proof.http_owner(&headers)?;
    Ok(StatusCode::NO_CONTENT)
}

async fn connections(
    State(proof): State<Arc<Proof>>,
    headers: HeaderMap,
) -> Result<Json<Vec<v1::Connection>>, ApiError> {
    let owner = proof.http_owner(&headers)?;
    let cancelled = || proof.stop.is_cancelled();
    let connections = v1::Service::new(&proof.app)
        .list_connections(proof.request(owner, &cancelled))
        .await?;
    Ok(Json(connections))
}

async fn open_session(
    State(proof): State<Arc<Proof>>,
    headers: HeaderMap,
    bytes: Result<Bytes, BytesRejection>,
) -> Result<(StatusCode, Json<v1::Session>), ApiError> {
    let owner = proof.http_owner(&headers)?;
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
    Ok((StatusCode::CREATED, Json(proof.open(owner, input).await?)))
}

async fn close_session(
    State(proof): State<Arc<Proof>>,
    Path(id): Path<String>,
    headers: HeaderMap,
) -> Result<StatusCode, ApiError> {
    let owner = proof.http_owner(&headers)?;
    let (_, lease) = proof.lookup(owner, &id)?;
    lease.close();
    timeout(HTTP_TIMEOUT, lease.finished.cancelled())
        .await
        .map_err(|_| Error::DeadlineExceeded)?;
    Ok(StatusCode::NO_CONTENT)
}

async fn upgrade(
    State(proof): State<Arc<Proof>>,
    Path(wire_id): Path<String>,
    headers: HeaderMap,
    socket: WebSocketUpgrade,
) -> Result<Response, ApiError> {
    if headers.get(header::ORIGIN) != Some(&proof.origin) {
        return Err(Error::PermissionDenied.into());
    }
    let owner = proof.owner(
        socket
            .requested_protocols()
            .filter_map(|value| value.to_str().ok())
            .find_map(|value| value.strip_prefix(AUTH_PROTOCOL_PREFIX)),
    )?;
    let socket = socket.protocols([SUBPROTOCOL]);
    if socket.selected_protocol().is_none() {
        return Err(Error::InvalidInput.into());
    }
    let (id, lease) = proof.lookup(owner, &wire_id)?;
    let attachment = lease.claim()?;
    let subscription = proof.sessions.subscribe(owner, id)?;
    let tracked = proof.tasks.token();
    Ok(socket
        .read_buffer_size(8192)
        .write_buffer_size(0)
        .max_write_buffer_size(16384)
        .max_frame_size(termera_session::CHUNK_BYTES)
        .max_message_size(termera_session::CHUNK_BYTES)
        .on_upgrade(move |socket| async move {
            let _tracked = tracked;
            let _attachment = attachment;
            stream::drive(socket, &proof, &lease, id, &wire_id, subscription).await;
        }))
}

fn router(proof: Arc<Proof>, bundle: PathBuf) -> Router {
    let origin = proof.origin.to_str().expect("validated browser origin");
    let websocket_origin = if let Some(host) = origin.strip_prefix("https://") {
        format!("wss://{host}")
    } else {
        format!("ws://{}", origin.trim_start_matches("http://"))
    };
    let csp = HeaderValue::from_str(&format!(
        "default-src 'self'; connect-src 'self' {websocket_origin}; object-src 'none'; base-uri 'none'; frame-ancestors 'none'; form-action 'self'"
    )).expect("validated content security policy");
    let api = Router::new()
        .route("/auth", post(authenticate))
        .route("/connections", get(connections))
        .route("/sessions", post(open_session))
        .route("/sessions/{id}", delete(close_session))
        .route("/sessions/{id}/stream", get(upgrade))
        .fallback(|| async { ApiError::from(Error::NotFound) })
        .layer(DefaultBodyLimit::max(4096))
        .layer(middleware::from_fn(
            |request: axum::extract::Request, next: Next| async move {
                timeout(HTTP_TIMEOUT, next.run(request))
                    .await
                    .unwrap_or_else(|_| ApiError::from(Error::DeadlineExceeded).into_response())
            },
        ))
        .with_state(proof);
    Router::new()
        .nest(v1::PATH_PREFIX, api)
        .route("/healthz", get(|| async { "ok\n" }))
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

pub async fn run(
    config: Config,
    shutdown: impl Future<Output = ()> + Send + 'static,
) -> Result<(), Box<dyn std::error::Error>> {
    if !config.bundle.join("workspace.html").is_file() || !config.bundle.join("assets").is_dir() {
        return Err(invalid_config("build the Svelte workspace and set TERMERA_WEB_BUNDLE").into());
    }
    let proof = Arc::new(Proof::new(config.origin, config.credentials)?);
    let listener = TcpListener::bind(config.bind).await?;
    eprintln!("Termera Web proof listening on {}", listener.local_addr()?);
    let stopped = proof.stop.clone();
    let service = axum::serve(listener, router(proof.clone(), config.bundle))
        .with_graceful_shutdown(stopped.cancelled_owned())
        .into_future();
    tokio::pin!(service);
    let result = tokio::select! {
        result = &mut service => result,
        () = shutdown => {
            proof.stop.cancel();
            timeout(HTTP_TIMEOUT, &mut service).await.unwrap_or_else(|_| Err(io::ErrorKind::TimedOut.into()))
        }
    };
    proof.stop.cancel();
    proof.tasks.close();
    proof.sessions.shutdown().await?;
    timeout(HTTP_TIMEOUT, proof.tasks.wait()).await?;
    result?;
    Ok(())
}
