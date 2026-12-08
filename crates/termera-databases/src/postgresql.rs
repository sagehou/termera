// SPDX-License-Identifier: GPL-3.0-only

//! PostgreSQL and CockroachDB adapter over the PostgreSQL wire protocol.

use std::{
    fmt,
    path::Path,
    sync::{
        Arc, Mutex,
        atomic::{AtomicBool, AtomicU64, AtomicUsize, Ordering},
    },
    time::{Duration, Instant},
};

use bytes::BytesMut;
use chrono::{DateTime, NaiveDate, NaiveDateTime, NaiveTime, Utc};
use postgres::{
    Client, Config, NoTls, Statement,
    config::SslMode,
    fallible_iterator::FallibleIterator,
    types::{FromSql, IsNull, ToSql, Type},
};
use rustls::{RootCertStore, pki_types::CertificateDer};
use serde_json::Value as JsonValue;
use termera_domain::{CapabilityFuture, Error, Owner, RequestContext};
use termera_security::SecretBytes;
use tokio::{
    runtime::Handle,
    sync::{OwnedSemaphorePermit, Semaphore, mpsc, oneshot},
    time::timeout_at,
};
use tokio_postgres_rustls::MakeRustlsConnect;
use uuid::Uuid;
use webpki_roots::TLS_SERVER_ROOTS;

use crate::{
    CancelHandle, Column, DatabaseCapabilities, DatabaseConnection, DatabaseEngine,
    DatabaseProfile, DatabaseProvider, DatabaseTls, MAX_COLUMNS, Parameters, Query, QueryActivity,
    QueryControl, QueryResult, Row, RowPage, RowStream, UpdateResult, Value,
    sql::{self, SqlDialect},
    stream::{
        PageBuilder, QueryGuard, Started, send_page, send_started, wait_for_cancel_settle,
        wait_for_start,
    },
};

const POSTGRES_CAPABILITIES: DatabaseCapabilities = DatabaseCapabilities::POSITIONAL_PARAMETERS
    .union(DatabaseCapabilities::STREAMING_RESULTS)
    .union(DatabaseCapabilities::QUERY_CANCELLATION)
    .union(DatabaseCapabilities::TRANSACTIONS)
    .union(DatabaseCapabilities::ROW_RETURNING)
    .union(DatabaseCapabilities::READ_ONLY_MODE);

const CANCEL_RETRY_INTERVAL: Duration = Duration::from_millis(50);
const CANCEL_RETRY_ATTEMPTS: usize = 20;
const ROW_CHANNEL_CAPACITY: usize = 4;

/// PostgreSQL or CockroachDB provider. Both engines use the PostgreSQL wire
/// protocol and the same adapter; the configured engine is reported back to the
/// registry.
pub struct PostgresProvider {
    engine: DatabaseEngine,
    runtime: Handle,
}

impl PostgresProvider {
    pub fn new(runtime: Handle) -> Self {
        Self {
            engine: DatabaseEngine::PostgreSql,
            runtime,
        }
    }

    pub fn cockroach(runtime: Handle) -> Self {
        Self {
            engine: DatabaseEngine::CockroachDb,
            runtime,
        }
    }

    pub fn for_engine(runtime: Handle, engine: DatabaseEngine) -> Result<Self, Error> {
        if !matches!(
            engine,
            DatabaseEngine::PostgreSql | DatabaseEngine::CockroachDb
        ) {
            return Err(Error::Unsupported);
        }
        Ok(Self { engine, runtime })
    }

    pub const fn capabilities() -> DatabaseCapabilities {
        POSTGRES_CAPABILITIES
    }
}

impl DatabaseProvider for PostgresProvider {
    fn engine(&self) -> DatabaseEngine {
        self.engine
    }

    fn capabilities(&self) -> DatabaseCapabilities {
        POSTGRES_CAPABILITIES
    }

    fn connect<'a>(
        &'a self,
        request: RequestContext<'a>,
        profile: &'a DatabaseProfile,
        credential: Option<&'a SecretBytes>,
    ) -> CapabilityFuture<'a, Box<dyn DatabaseConnection>> {
        Box::pin(async move {
            request.check()?;
            if profile.engine() != self.engine {
                return Err(Error::Unsupported);
            }
            let (host, port, tls_mode) = match profile.endpoint() {
                crate::DatabaseEndpoint::Network { host, port, tls } => {
                    (host.clone(), port.get(), *tls)
                }
                crate::DatabaseEndpoint::File { .. } => return Err(Error::InvalidInput),
            };
            if tls_mode == DatabaseTls::Disabled && profile.tls_root().is_some() {
                return Err(Error::InvalidInput);
            }
            let database = profile.database().to_owned();
            let username = profile.username().map(str::to_owned);
            let secret = match credential {
                Some(secret) => Some(
                    std::str::from_utf8(secret.as_bytes())
                        .map_err(|_| Error::InvalidInput)?
                        .to_owned(),
                ),
                None => None,
            };
            let tls_root = profile.tls_root().map(Path::to_owned);
            let read_only = profile.read_only();
            let deadline = request.deadline();
            let owner = request.owner();
            let engine = self.engine;
            let runtime = self.runtime.clone();
            let job = self.runtime.spawn_blocking(move || {
                open_connection(
                    &host,
                    port,
                    &database,
                    username.as_deref(),
                    secret.as_deref(),
                    tls_mode,
                    tls_root.as_deref(),
                    read_only,
                    deadline,
                )
            });
            let wait = {
                let _entered = self.runtime.enter();
                timeout_at(deadline.into(), job)
            };
            let (client, cancel_token, tls) = wait
                .await
                .map_err(|_| Error::DeadlineExceeded)?
                .map_err(|_| Error::Internal)??;
            request.check()?;
            Ok(Box::new(PostgresConnection {
                owner,
                engine,
                runtime,
                read_only,
                state: Arc::new(ConnectionState::new(client, cancel_token, tls)),
            }) as Box<dyn DatabaseConnection>)
        })
    }
}

#[allow(clippy::too_many_arguments)]
fn open_connection(
    host: &str,
    port: u16,
    database: &str,
    username: Option<&str>,
    secret: Option<&str>,
    tls_mode: DatabaseTls,
    tls_root: Option<&Path>,
    read_only: bool,
    deadline: Instant,
) -> Result<(Client, postgres::CancelToken, PostgresTls), Error> {
    let remaining = deadline
        .checked_duration_since(Instant::now())
        .filter(|remaining| !remaining.is_zero())
        .ok_or(Error::DeadlineExceeded)?;
    let tls = build_tls(tls_mode, tls_root)?;
    let mut config = Config::new();
    config
        .host(host)
        .port(port)
        .dbname(database)
        .application_name("termera")
        .connect_timeout(remaining)
        .ssl_mode(match tls_mode {
            DatabaseTls::Disabled => SslMode::Disable,
            DatabaseTls::Required => SslMode::Require,
        });
    if let Some(username) = username {
        config.user(username);
    }
    if let Some(secret) = secret {
        config.password(secret);
    }
    let mut client = match &tls {
        PostgresTls::Disabled => config.connect(NoTls),
        PostgresTls::Rustls(connector) => config.connect(connector.clone()),
    }
    .map_err(postgres_error)?;
    if read_only {
        client
            .batch_execute("SET default_transaction_read_only = on")
            .map_err(postgres_error)?;
    }
    let cancel_token = client.cancel_token();
    Ok((client, cancel_token, tls))
}

#[derive(Clone)]
enum PostgresTls {
    Disabled,
    Rustls(MakeRustlsConnect),
}

impl PostgresTls {
    fn cancel(&self, token: &postgres::CancelToken) {
        match self {
            Self::Disabled => {
                let _ = token.cancel_query(NoTls);
            }
            Self::Rustls(connector) => {
                let _ = token.cancel_query(connector.clone());
            }
        }
    }
}

fn build_tls(mode: DatabaseTls, root: Option<&Path>) -> Result<PostgresTls, Error> {
    match mode {
        DatabaseTls::Disabled => {
            if root.is_some() {
                Err(Error::InvalidInput)
            } else {
                Ok(PostgresTls::Disabled)
            }
        }
        DatabaseTls::Required => {
            let mut roots = RootCertStore::empty();
            roots.extend(TLS_SERVER_ROOTS.iter().cloned());
            if let Some(path) = root {
                add_root_certificate(&mut roots, path)?;
            }
            let config = rustls::ClientConfig::builder()
                .with_root_certificates(roots)
                .with_no_client_auth();
            Ok(PostgresTls::Rustls(MakeRustlsConnect::new(config)))
        }
    }
}

fn add_root_certificate(roots: &mut RootCertStore, path: &Path) -> Result<(), Error> {
    let data = std::fs::read(path).map_err(|error| match error.kind() {
        std::io::ErrorKind::NotFound => Error::NotFound,
        std::io::ErrorKind::PermissionDenied => Error::PermissionDenied,
        _ => Error::Unavailable,
    })?;
    if data.is_empty() {
        return Err(Error::InvalidInput);
    }
    let mut reader = data.as_slice();
    let mut added = 0_usize;
    for certificate in rustls_pemfile::certs(&mut reader) {
        let certificate = certificate.map_err(|_| Error::InvalidInput)?;
        roots.add(certificate).map_err(|_| Error::InvalidInput)?;
        added += 1;
    }
    if added == 0 {
        roots
            .add(CertificateDer::from(data))
            .map_err(|_| Error::InvalidInput)?;
    }
    Ok(())
}

struct ConnectionState {
    client: Mutex<Option<Client>>,
    queries: Arc<Semaphore>,
    current: Mutex<Option<(u64, QueryActivity)>>,
    next_query: AtomicU64,
    closed: AtomicBool,
    active: Arc<AtomicBool>,
    pending_cancels: Arc<AtomicUsize>,
    cancel_token: postgres::CancelToken,
    tls: PostgresTls,
}

impl ConnectionState {
    fn new(client: Client, cancel_token: postgres::CancelToken, tls: PostgresTls) -> Self {
        Self {
            client: Mutex::new(Some(client)),
            queries: Arc::new(Semaphore::new(1)),
            current: Mutex::new(None),
            next_query: AtomicU64::new(1),
            closed: AtomicBool::new(false),
            active: Arc::new(AtomicBool::new(false)),
            pending_cancels: Arc::new(AtomicUsize::new(0)),
            cancel_token,
            tls,
        }
    }

    fn acquire(&self) -> Result<OwnedSemaphorePermit, Error> {
        self.queries
            .clone()
            .try_acquire_owned()
            .map_err(|_| Error::ResourceExhausted)
    }

    fn begin(&self, activity: QueryActivity) -> Result<u64, Error> {
        let id = self.next_query.fetch_add(1, Ordering::Relaxed);
        let mut current = self.current.lock().map_err(|_| Error::Internal)?;
        if current.is_some() {
            return Err(Error::ResourceExhausted);
        }
        *current = Some((id, activity));
        Ok(id)
    }

    fn finish(&self, id: u64) {
        if let Ok(mut current) = self.current.lock()
            && current.as_ref().is_some_and(|(current, _)| *current == id)
        {
            *current = None;
        }
    }

    fn interrupt_current(&self) {
        if let Ok(current) = self.current.lock()
            && let Some((_, activity)) = current.as_ref()
            && !activity.is_completed()
        {
            activity.abandon();
        }
    }
}

struct PostgresConnection {
    owner: Owner,
    engine: DatabaseEngine,
    runtime: Handle,
    read_only: bool,
    state: Arc<ConnectionState>,
}

impl Drop for PostgresConnection {
    fn drop(&mut self) {
        let client = self
            .state
            .client
            .try_lock()
            .ok()
            .and_then(|mut client| client.take());
        if let Some(client) = client {
            // `postgres::Client::drop` blocks on its own connection runtime.
            // Finish it on a plain thread so dropping a connection from inside
            // the Tokio runtime cannot start a nested runtime.
            std::thread::spawn(move || {
                let _ = client.close();
            });
        }
    }
}

impl DatabaseConnection for PostgresConnection {
    fn engine(&self) -> DatabaseEngine {
        self.engine
    }

    fn capabilities(&self) -> DatabaseCapabilities {
        if self.read_only {
            DatabaseCapabilities::POSITIONAL_PARAMETERS
                .union(DatabaseCapabilities::STREAMING_RESULTS)
                .union(DatabaseCapabilities::QUERY_CANCELLATION)
                .union(DatabaseCapabilities::READ_ONLY_MODE)
        } else {
            POSTGRES_CAPABILITIES
        }
    }

    fn execute<'a>(
        &'a self,
        request: RequestContext<'a>,
        query: Query,
        control: &'a QueryControl,
    ) -> CapabilityFuture<'a, QueryResult> {
        Box::pin(async move {
            request.check()?;
            if request.owner() != self.owner {
                return Err(Error::NotFound);
            }
            if self.state.closed.load(Ordering::Acquire) {
                return Err(Error::Unavailable);
            }
            if control.is_cancelled() {
                return Err(Error::Cancelled);
            }
            if matches!(query.parameters(), Parameters::Named(_)) {
                return Err(Error::Unsupported);
            }
            if self.read_only {
                sql::ensure_read_only(query.sql(), SqlDialect::PostgreSql)?;
            } else {
                sql::ensure_single_statement(query.sql(), SqlDialect::PostgreSql)?;
            }
            let permit = self.state.acquire()?;
            if self.state.closed.load(Ordering::Acquire) {
                return Err(Error::Unavailable);
            }
            wait_for_cancel_settle(self.state.pending_cancels.as_ref(), request).await?;
            let active = ActiveGuard::new(self.state.active.clone());
            let cancel = cancel_handle(
                self.state.cancel_token.clone(),
                self.state.tls.clone(),
                self.state.active.clone(),
                self.state.pending_cancels.clone(),
            );
            let activity = QueryActivity::new(control.clone(), request.deadline(), cancel);
            let id = match self.state.begin(activity.clone()) {
                Ok(id) => id,
                Err(error) => {
                    drop(active);
                    return Err(error);
                }
            };
            if self.state.closed.load(Ordering::Acquire) {
                activity.abandon();
                self.state.finish(id);
                return Err(Error::Unavailable);
            }
            let (meta_tx, mut meta_rx) = oneshot::channel();
            let (row_tx, row_rx) = mpsc::channel(ROW_CHANNEL_CAPACITY);
            let (completion_tx, completion_rx) = oneshot::channel();
            let worker_activity = activity.clone();
            let worker_state = self.state.clone();
            let job = self.runtime.spawn_blocking(move || {
                let finish = FinishGuard {
                    state: worker_state.clone(),
                    id,
                };
                run_query(&worker_state, &worker_activity, &query, meta_tx, row_tx);
                drop(active);
                drop(permit);
                drop(finish);
                let _ = completion_tx.send(());
            });
            let mut guard = QueryGuard {
                activity: activity.clone(),
                armed: true,
            };
            let started = match wait_for_start(&mut meta_rx, &activity, request).await {
                Ok(started) => started,
                Err(error) => {
                    guard.armed = false;
                    activity.abandon();
                    let _ = job.await;
                    return Err(error);
                }
            };
            match started {
                Started::Rows(columns) => {
                    let stream =
                        RowStream::with_completion(row_rx, activity.clone(), completion_rx);
                    guard.armed = false;
                    drop(job);
                    QueryResult::rows(columns, stream)
                }
                Started::Affected(update) => {
                    guard.armed = false;
                    let _ = job.await;
                    Ok(QueryResult::Affected(update))
                }
            }
        })
    }

    fn close<'a>(&'a self, request: RequestContext<'a>) -> CapabilityFuture<'a, ()> {
        Box::pin(async move {
            request.check()?;
            self.state.closed.store(true, Ordering::Release);
            self.state.interrupt_current();
            let wait = self.state.queries.clone().acquire_owned();
            let wait = {
                let _entered = self.runtime.enter();
                timeout_at(request.deadline().into(), wait)
            };
            match wait.await {
                Ok(Ok(permit)) => {
                    self.state.interrupt_current();
                    let client = {
                        let mut client = self.state.client.try_lock().map_err(lock_error)?;
                        client.take()
                    };
                    drop(permit);
                    if let Some(client) = client {
                        let job = self.runtime.spawn_blocking(move || {
                            let _ = client.close();
                        });
                        let wait = {
                            let _entered = self.runtime.enter();
                            timeout_at(request.deadline().into(), job)
                        };
                        let _ = wait.await;
                    }
                    request.check()
                }
                Ok(Err(_)) => Err(Error::Internal),
                Err(_) => Err(Error::DeadlineExceeded),
            }
        })
    }
}

struct ActiveGuard {
    active: Arc<AtomicBool>,
}

impl ActiveGuard {
    fn new(active: Arc<AtomicBool>) -> Self {
        active.store(true, Ordering::Release);
        Self { active }
    }
}

impl Drop for ActiveGuard {
    fn drop(&mut self) {
        self.active.store(false, Ordering::Release);
    }
}

struct FinishGuard {
    state: Arc<ConnectionState>,
    id: u64,
}

impl Drop for FinishGuard {
    fn drop(&mut self) {
        self.state.finish(self.id);
    }
}

fn cancel_handle(
    token: postgres::CancelToken,
    tls: PostgresTls,
    active: Arc<AtomicBool>,
    pending: Arc<AtomicUsize>,
) -> CancelHandle {
    Arc::new(move || {
        let token = token.clone();
        let tls = tls.clone();
        let active = active.clone();
        let pending = pending.clone();
        pending.fetch_add(1, Ordering::AcqRel);
        std::thread::spawn(move || {
            for _ in 0..CANCEL_RETRY_ATTEMPTS {
                if !active.load(Ordering::Acquire) {
                    break;
                }
                tls.cancel(&token);
                std::thread::sleep(CANCEL_RETRY_INTERVAL);
            }
            pending.fetch_sub(1, Ordering::AcqRel);
        });
    })
}

fn run_query(
    state: &ConnectionState,
    activity: &QueryActivity,
    query: &Query,
    meta: oneshot::Sender<Result<Started, Error>>,
    rows: mpsc::Sender<Result<RowPage, Error>>,
) {
    let mut meta = Some(meta);
    let mut rows = Some(rows);
    let result = execute_with_connection(state, activity, query, &mut meta, &mut rows);
    if let Err(error) = result {
        if let Some(meta) = meta.take() {
            let _ = meta.send(Err(error));
        } else if let Some(rows) = rows.take() {
            if activity.check().is_err() {
                let _ = rows.try_send(Err(error));
            } else {
                let _ = rows.blocking_send(Err(error));
            }
        }
    }
    activity.complete();
}

fn execute_with_connection(
    state: &ConnectionState,
    activity: &QueryActivity,
    query: &Query,
    meta: &mut Option<oneshot::Sender<Result<Started, Error>>>,
    rows: &mut Option<mpsc::Sender<Result<RowPage, Error>>>,
) -> Result<(), Error> {
    activity.check()?;
    let mut client = state.client.try_lock().map_err(lock_error)?;
    let client = client.as_mut().ok_or(Error::Unavailable)?;
    let facts = sql::inspect(query.sql(), SqlDialect::PostgreSql)?;
    if is_utility_statement(&facts.first_keyword) {
        if !query.parameters().is_empty() {
            return Err(Error::InvalidInput);
        }
        client
            .batch_execute(query.sql())
            .map_err(query_error(activity))?;
        send_started(meta, Started::Affected(UpdateResult::new(0, None)))?;
        return Ok(());
    }
    let statement: Statement = client.prepare(query.sql()).map_err(query_error(activity))?;
    let parameters = build_parameters(query, &statement)?;
    let columns = statement.columns();
    if columns.len() > MAX_COLUMNS {
        return Err(Error::ResourceExhausted);
    }
    let metadata = columns
        .iter()
        .map(|column| {
            Column::new(
                column.name().to_owned(),
                Some(column.type_().name().to_owned()),
            )
        })
        .collect::<Result<Vec<_>, _>>()?;
    if metadata.is_empty() {
        let references = parameters
            .iter()
            .map(|parameter| parameter as &(dyn ToSql + Sync))
            .collect::<Vec<_>>();
        let changed = client
            .execute(&statement, &references)
            .map_err(query_error(activity))?;
        send_started(meta, Started::Affected(UpdateResult::new(changed, None)))?;
        return Ok(());
    }
    send_started(meta, Started::Rows(metadata))?;
    let mut sql_rows = client
        .query_raw(&statement, parameters.iter())
        .map_err(query_error(activity))?;
    let mut pages = PageBuilder::new();
    while let Some(row) = sql_rows.next().map_err(query_error(activity))? {
        activity.check()?;
        let row = row_from_postgres(&row)?;
        if let Some(page) = pages.push(row)? {
            send_page(rows, page, activity)?;
        }
    }
    send_page(rows, pages.finish()?, activity)?;
    Ok(())
}

fn is_utility_statement(keyword: &str) -> bool {
    matches!(
        keyword,
        "BEGIN"
            | "COMMIT"
            | "ROLLBACK"
            | "ABORT"
            | "END"
            | "SAVEPOINT"
            | "RELEASE"
            | "SET"
            | "RESET"
            | "CREATE"
            | "ALTER"
            | "DROP"
            | "TRUNCATE"
            | "GRANT"
            | "REVOKE"
            | "COMMENT"
            | "VACUUM"
            | "ANALYZE"
            | "REINDEX"
            | "CLUSTER"
            | "REFRESH"
            | "CHECKPOINT"
            | "DISCARD"
            | "DEALLOCATE"
            | "LISTEN"
            | "UNLISTEN"
            | "NOTIFY"
            | "DO"
            | "DECLARE"
            | "IMPORT"
            | "SECURITY"
            | "REASSIGN"
            | "LOCK"
    )
}

fn build_parameters<'a>(
    query: &'a Query,
    statement: &Statement,
) -> Result<Vec<Parameter<'a>>, Error> {
    let expected = statement.params().len();
    let values = match query.parameters() {
        Parameters::None => {
            if expected != 0 {
                return Err(Error::InvalidInput);
            }
            Vec::new()
        }
        Parameters::Positional(values) => {
            if values.len() != expected {
                return Err(Error::InvalidInput);
            }
            values.iter().map(Parameter::new).collect()
        }
        Parameters::Named(_) => return Err(Error::Unsupported),
    };
    for (parameter, ty) in values.iter().zip(statement.params()) {
        if !parameter.accepts_type(ty) {
            return Err(Error::InvalidInput);
        }
    }
    Ok(values)
}

struct Parameter<'a>(&'a Value);

impl<'a> Parameter<'a> {
    fn new(value: &'a Value) -> Self {
        Self(value)
    }

    fn accepts_type(&self, ty: &Type) -> bool {
        match self.0 {
            Value::Null => true,
            Value::Bool(_) => ty == &Type::BOOL,
            Value::Integer(value) => {
                if ty == &Type::INT2 {
                    i16::try_from(*value).is_ok()
                } else if ty == &Type::INT4 {
                    i32::try_from(*value).is_ok()
                } else if ty == &Type::OID {
                    u32::try_from(*value).is_ok()
                } else {
                    ty == &Type::INT8
                }
            }
            Value::Real(value) => {
                if ty == &Type::FLOAT4 {
                    !value.is_finite() || value.abs() <= f64::from(f32::MAX)
                } else {
                    ty == &Type::FLOAT8
                }
            }
            Value::Bytes(_) => ty == &Type::BYTEA,
            Value::Text(_) => {
                ty == &Type::TEXT
                    || ty == &Type::VARCHAR
                    || ty == &Type::BPCHAR
                    || ty == &Type::NAME
                    || ty == &Type::UNKNOWN
                    || ty == &Type::UUID
                    || ty == &Type::JSON
                    || ty == &Type::JSONB
                    || ty == &Type::NUMERIC
                    || ty == &Type::DATE
                    || ty == &Type::TIME
                    || ty == &Type::TIMESTAMP
                    || ty == &Type::TIMESTAMPTZ
                    || ty == &Type::INET
                    || ty.name() == "citext"
            }
        }
    }
}

impl fmt::Debug for Parameter<'_> {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter.write_str("Parameter(..)")
    }
}

impl ToSql for Parameter<'_> {
    fn to_sql(
        &self,
        ty: &Type,
        out: &mut BytesMut,
    ) -> Result<IsNull, Box<dyn std::error::Error + Sync + Send>> {
        match self.0 {
            Value::Null => Ok(IsNull::Yes),
            Value::Bool(value) => value.to_sql(ty, out),
            Value::Integer(value) => {
                if ty == &Type::INT2 {
                    i16::try_from(*value)
                        .map_err(|_| parameter_error())?
                        .to_sql(ty, out)
                } else if ty == &Type::INT4 {
                    i32::try_from(*value)
                        .map_err(|_| parameter_error())?
                        .to_sql(ty, out)
                } else if ty == &Type::INT8 {
                    value.to_sql(ty, out)
                } else if ty == &Type::OID {
                    u32::try_from(*value)
                        .map_err(|_| parameter_error())?
                        .to_sql(ty, out)
                } else {
                    Err(parameter_error())
                }
            }
            Value::Real(value) => {
                if ty == &Type::FLOAT4 {
                    if value.is_finite() && value.abs() > f64::from(f32::MAX) {
                        return Err(parameter_error());
                    }
                    (*value as f32).to_sql(ty, out)
                } else if ty == &Type::FLOAT8 {
                    value.to_sql(ty, out)
                } else {
                    Err(parameter_error())
                }
            }
            Value::Text(value) => {
                out.extend_from_slice(value.as_bytes());
                Ok(IsNull::No)
            }
            Value::Bytes(value) => {
                out.extend_from_slice(value);
                Ok(IsNull::No)
            }
        }
    }

    fn accepts(_: &Type) -> bool {
        true
    }

    fn encode_format(&self, ty: &Type) -> postgres::types::Format {
        if matches!(self.0, Value::Text(_)) && ty != &Type::BYTEA {
            postgres::types::Format::Text
        } else {
            postgres::types::Format::Binary
        }
    }

    postgres_types::to_sql_checked!();
}

fn parameter_error() -> Box<dyn std::error::Error + Sync + Send> {
    Box::new(std::io::Error::new(
        std::io::ErrorKind::InvalidInput,
        "parameter does not fit the inferred PostgreSQL type",
    ))
}

fn row_from_postgres(row: &postgres::Row) -> Result<Row, Error> {
    let mut values = Vec::with_capacity(row.len());
    for (index, column) in row.columns().iter().enumerate() {
        values.push(postgres_value(row, index, column.type_())?);
    }
    Row::new(values)
}

fn postgres_value(row: &postgres::Row, index: usize, ty: &Type) -> Result<Value, Error> {
    if ty == &Type::BOOL {
        return get::<bool>(row, index).map(optional_bool);
    }
    if ty == &Type::INT2 {
        return get::<i16>(row, index)
            .map(|value| value.map_or(Value::Null, |value| Value::Integer(i64::from(value))));
    }
    if ty == &Type::INT4 {
        return get::<i32>(row, index)
            .map(|value| value.map_or(Value::Null, |value| Value::Integer(i64::from(value))));
    }
    if ty == &Type::INT8 {
        return get::<i64>(row, index).map(|value| value.map_or(Value::Null, Value::Integer));
    }
    if ty == &Type::OID {
        return get::<u32>(row, index)
            .map(|value| value.map_or(Value::Null, |value| Value::Integer(i64::from(value))));
    }
    if ty == &Type::FLOAT4 {
        return get::<f32>(row, index)
            .map(|value| value.map_or(Value::Null, |value| Value::Real(f64::from(value))));
    }
    if ty == &Type::FLOAT8 {
        return get::<f64>(row, index).map(|value| value.map_or(Value::Null, Value::Real));
    }
    if ty == &Type::BYTEA {
        return get::<Vec<u8>>(row, index).map(|value| value.map_or(Value::Null, Value::Bytes));
    }
    if ty == &Type::TEXT
        || ty == &Type::VARCHAR
        || ty == &Type::BPCHAR
        || ty == &Type::NAME
        || ty == &Type::UNKNOWN
        || ty.name() == "citext"
    {
        return get::<String>(row, index).map(|value| value.map_or(Value::Null, Value::Text));
    }
    if ty == &Type::UUID {
        return get::<Uuid>(row, index)
            .map(|value| value.map_or(Value::Null, |value| Value::Text(value.to_string())));
    }
    if ty == &Type::JSON || ty == &Type::JSONB {
        return get::<JsonValue>(row, index)
            .map(|value| value.map_or(Value::Null, |value| Value::Text(value.to_string())));
    }
    if ty == &Type::DATE {
        return get::<NaiveDate>(row, index)
            .map(|value| value.map_or(Value::Null, |value| Value::Text(value.to_string())));
    }
    if ty == &Type::TIME {
        return get::<NaiveTime>(row, index)
            .map(|value| value.map_or(Value::Null, |value| Value::Text(value.to_string())));
    }
    if ty == &Type::TIMESTAMP {
        return get::<NaiveDateTime>(row, index)
            .map(|value| value.map_or(Value::Null, |value| Value::Text(value.to_string())));
    }
    if ty == &Type::TIMESTAMPTZ {
        return get::<DateTime<Utc>>(row, index)
            .map(|value| value.map_or(Value::Null, |value| Value::Text(value.to_rfc3339())));
    }
    if ty == &Type::INET {
        return get::<std::net::IpAddr>(row, index)
            .map(|value| value.map_or(Value::Null, |value| Value::Text(value.to_string())));
    }
    Err(Error::Unsupported)
}

fn get<'a, T: FromSql<'a>>(row: &'a postgres::Row, index: usize) -> Result<Option<T>, Error> {
    row.try_get(index).map_err(|_| Error::Unsupported)
}

fn optional_bool(value: Option<bool>) -> Value {
    value.map_or(Value::Null, Value::Bool)
}

fn lock_error<T>(error: std::sync::TryLockError<T>) -> Error {
    match error {
        std::sync::TryLockError::WouldBlock => Error::ResourceExhausted,
        std::sync::TryLockError::Poisoned(_) => Error::Internal,
    }
}

fn query_error<'a>(activity: &'a QueryActivity) -> impl FnOnce(postgres::Error) -> Error + 'a {
    move |error| {
        let mapped = postgres_error(error);
        if mapped == Error::Cancelled {
            activity.check().err().unwrap_or(Error::Cancelled)
        } else {
            mapped
        }
    }
}

fn postgres_error(error: postgres::Error) -> Error {
    let Some(code) = error.code() else {
        return Error::Unavailable;
    };
    let code = code.code();
    match code {
        "57014" => Error::Cancelled,
        "42501" | "25006" => Error::PermissionDenied,
        "42P01" => Error::NotFound,
        _ => match code.get(..2).unwrap_or(code) {
            "08" | "57" | "58" => Error::Unavailable,
            "22" | "21" | "25" | "39" | "44" | "0B" => Error::InvalidInput,
            "23" | "40" | "55" => Error::Conflict,
            "28" => Error::AuthenticationFailed,
            "3D" | "3F" => Error::NotFound,
            "42" => Error::InvalidInput,
            "53" | "54" => Error::ResourceExhausted,
            "0A" => Error::Unsupported,
            _ => Error::Internal,
        },
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn provider_routes_postgres_and_cockroach() {
        let runtime = tokio::runtime::Builder::new_current_thread()
            .build()
            .unwrap();
        let postgres = PostgresProvider::new(runtime.handle().clone());
        let cockroach = PostgresProvider::cockroach(runtime.handle().clone());
        assert_eq!(postgres.engine(), DatabaseEngine::PostgreSql);
        assert_eq!(cockroach.engine(), DatabaseEngine::CockroachDb);
        assert_eq!(
            PostgresProvider::for_engine(runtime.handle().clone(), DatabaseEngine::MySql)
                .err()
                .unwrap(),
            Error::Unsupported
        );
        let capabilities = PostgresProvider::capabilities();
        assert!(capabilities.contains(DatabaseCapabilities::POSITIONAL_PARAMETERS));
        assert!(capabilities.contains(DatabaseCapabilities::STREAMING_RESULTS));
        assert!(capabilities.contains(DatabaseCapabilities::QUERY_CANCELLATION));
        assert!(capabilities.contains(DatabaseCapabilities::TRANSACTIONS));
        assert!(capabilities.contains(DatabaseCapabilities::ROW_RETURNING));
        assert!(!capabilities.contains(DatabaseCapabilities::NAMED_PARAMETERS));
    }
}
