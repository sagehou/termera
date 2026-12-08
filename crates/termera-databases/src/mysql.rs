// SPDX-License-Identifier: GPL-3.0-only

//! MySQL, MariaDB and TiDB adapter over the MySQL wire protocol.

use std::{
    path::Path,
    sync::{
        Arc, Mutex,
        atomic::{AtomicBool, AtomicU64, AtomicUsize, Ordering},
    },
    time::{Duration, Instant},
};

use mysql::{
    Column as MySqlColumn, Conn, DriverError, Error as MySqlError, Opts, OptsBuilder, Params, Row,
    SslOpts, Value as MySqlValue,
    consts::{ColumnFlags, ColumnType},
    prelude::{Protocol, Queryable},
};
use termera_domain::{CapabilityFuture, Error, Owner, RequestContext};
use termera_security::SecretBytes;
use tokio::{
    runtime::Handle,
    sync::{OwnedSemaphorePermit, Semaphore, mpsc, oneshot},
    time::timeout_at,
};

use crate::{
    CancelHandle, Column, DatabaseCapabilities, DatabaseConnection, DatabaseEngine,
    DatabaseProfile, DatabaseProvider, DatabaseTls, MAX_COLUMNS, Parameters, Query, QueryActivity,
    QueryControl, QueryResult, Row as ResultRow, RowPage, RowStream, UpdateResult, Value,
    sql::{self, SqlDialect},
    stream::{
        PageBuilder, QueryGuard, Started, send_page, send_started, wait_for_cancel_settle,
        wait_for_start,
    },
};

const MYSQL_CAPABILITIES: DatabaseCapabilities = DatabaseCapabilities::POSITIONAL_PARAMETERS
    .union(DatabaseCapabilities::STREAMING_RESULTS)
    .union(DatabaseCapabilities::QUERY_CANCELLATION)
    .union(DatabaseCapabilities::TRANSACTIONS)
    .union(DatabaseCapabilities::READ_ONLY_MODE);

const CANCEL_RETRY_INTERVAL: Duration = Duration::from_millis(50);
const CANCEL_RETRY_ATTEMPTS: usize = 20;
const ADMIN_TIMEOUT: Duration = Duration::from_secs(5);
const ROW_CHANNEL_CAPACITY: usize = 4;

/// MySQL-family provider. MySQL, MariaDB and TiDB share the wire protocol and
/// the adapter; each provider instance reports the engine selected at
/// construction so a workbench can register all three independently.
pub struct MysqlProvider {
    engine: DatabaseEngine,
    runtime: Handle,
}

impl MysqlProvider {
    pub fn new(runtime: Handle) -> Self {
        Self {
            engine: DatabaseEngine::MySql,
            runtime,
        }
    }

    pub fn mariadb(runtime: Handle) -> Self {
        Self {
            engine: DatabaseEngine::MariaDb,
            runtime,
        }
    }

    pub fn tidb(runtime: Handle) -> Self {
        Self {
            engine: DatabaseEngine::TiDb,
            runtime,
        }
    }

    pub fn for_engine(runtime: Handle, engine: DatabaseEngine) -> Result<Self, Error> {
        if !matches!(
            engine,
            DatabaseEngine::MySql | DatabaseEngine::MariaDb | DatabaseEngine::TiDb
        ) {
            return Err(Error::Unsupported);
        }
        Ok(Self { engine, runtime })
    }

    pub const fn capabilities() -> DatabaseCapabilities {
        MYSQL_CAPABILITIES
    }
}

impl DatabaseProvider for MysqlProvider {
    fn engine(&self) -> DatabaseEngine {
        self.engine
    }

    fn capabilities(&self) -> DatabaseCapabilities {
        MYSQL_CAPABILITIES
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
            let (connection, admin, connection_id) = wait
                .await
                .map_err(|_| Error::DeadlineExceeded)?
                .map_err(|_| Error::Internal)??;
            request.check()?;
            let state = ConnectionState::new(connection, admin, connection_id);
            Ok(Box::new(MysqlConnection {
                owner,
                engine,
                runtime,
                read_only,
                state: Arc::new(state),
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
) -> Result<(Conn, Conn, u64), Error> {
    let remaining = deadline
        .checked_duration_since(Instant::now())
        .filter(|remaining| !remaining.is_zero())
        .ok_or(Error::DeadlineExceeded)?;
    let opts = build_opts(
        host, port, database, username, secret, tls_mode, tls_root, remaining,
    )?;
    let mut connection = Conn::new(opts.clone()).map_err(mysql_error)?;
    if read_only {
        configure_read_only(&mut connection)?;
    }
    let admin_opts: Opts = OptsBuilder::from_opts(opts)
        .read_timeout(Some(ADMIN_TIMEOUT))
        .write_timeout(Some(ADMIN_TIMEOUT))
        .into();
    let admin = Conn::new(admin_opts).map_err(mysql_error)?;
    // TiDB reports 64-bit connection IDs, while the MySQL handshake field is
    // 32-bit. Ask the server for the identifier used by KILL QUERY.
    let connection_id: u64 = connection
        .query_first("SELECT CONNECTION_ID()")
        .map_err(mysql_error)?
        .ok_or(Error::Internal)?;
    Ok((connection, admin, connection_id))
}

#[allow(clippy::too_many_arguments)]
fn build_opts(
    host: &str,
    port: u16,
    database: &str,
    username: Option<&str>,
    secret: Option<&str>,
    tls_mode: DatabaseTls,
    tls_root: Option<&Path>,
    timeout: Duration,
) -> Result<Opts, Error> {
    let ssl = match tls_mode {
        DatabaseTls::Disabled => {
            if tls_root.is_some() {
                return Err(Error::InvalidInput);
            }
            None
        }
        DatabaseTls::Required => Some(match tls_root {
            Some(path) => SslOpts::default().with_root_cert_path(Some(path.to_owned())),
            None => SslOpts::default(),
        }),
    };
    let mut builder = OptsBuilder::new()
        .ip_or_hostname(Some(host))
        .tcp_port(port)
        .prefer_socket(false)
        .tcp_nodelay(true)
        .tcp_connect_timeout(Some(timeout))
        .db_name(Some(database))
        .ssl_opts(ssl);
    if let Some(username) = username {
        builder = builder.user(Some(username));
    }
    if let Some(secret) = secret {
        builder = builder.pass(Some(secret));
    }
    Ok(builder.into())
}

fn configure_read_only(connection: &mut Conn) -> Result<(), Error> {
    match connection.query_drop("SET SESSION TRANSACTION READ ONLY") {
        Ok(()) => Ok(()),
        Err(error) if is_read_only_unavailable(&error) => {
            match connection.query_drop("SET SESSION tx_read_only = 1") {
                Ok(()) => Ok(()),
                Err(error) if is_read_only_unavailable(&error) => {
                    // TiDB currently treats session read-only as a no-op. The
                    // adapter's statement allowlist remains the write boundary.
                    Ok(())
                }
                Err(error) => Err(mysql_error(error)),
            }
        }
        Err(error) => Err(mysql_error(error)),
    }
}

fn is_read_only_unavailable(error: &MySqlError) -> bool {
    matches!(
        error,
        MySqlError::MySqlError(server) if matches!(server.code, 1064 | 1065 | 1235)
    )
}

struct ConnectionState {
    connection: Mutex<Option<Conn>>,
    queries: Arc<Semaphore>,
    current: Mutex<Option<(u64, QueryActivity)>>,
    next_query: AtomicU64,
    closed: AtomicBool,
    active: Arc<AtomicBool>,
    pending_cancels: Arc<AtomicUsize>,
    cancel: tokio::sync::mpsc::UnboundedSender<CancelMessage>,
    canceller: Mutex<Option<std::thread::JoinHandle<()>>>,
}

enum CancelMessage {
    Query,
    Shutdown,
}

impl ConnectionState {
    fn new(connection: Conn, admin: Conn, connection_id: u64) -> Self {
        let (cancel, receiver) = tokio::sync::mpsc::unbounded_channel();
        let active = Arc::new(AtomicBool::new(false));
        let pending = Arc::new(AtomicUsize::new(0));
        let worker_active = active.clone();
        let worker_pending = pending.clone();
        let canceller = std::thread::spawn(move || {
            cancel_loop(
                admin,
                receiver,
                worker_active,
                worker_pending,
                connection_id,
            );
        });
        Self {
            connection: Mutex::new(Some(connection)),
            queries: Arc::new(Semaphore::new(1)),
            current: Mutex::new(None),
            next_query: AtomicU64::new(1),
            closed: AtomicBool::new(false),
            active,
            pending_cancels: pending,
            cancel,
            canceller: Mutex::new(Some(canceller)),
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

fn cancel_loop(
    mut admin: Conn,
    mut receiver: tokio::sync::mpsc::UnboundedReceiver<CancelMessage>,
    active: Arc<AtomicBool>,
    pending: Arc<AtomicUsize>,
    connection_id: u64,
) {
    while let Some(message) = receiver.blocking_recv() {
        match message {
            CancelMessage::Shutdown => break,
            CancelMessage::Query => {
                for _ in 0..CANCEL_RETRY_ATTEMPTS {
                    if !active.load(Ordering::Acquire) {
                        break;
                    }
                    let _ = admin.query_drop(format!("KILL QUERY {connection_id}"));
                    std::thread::sleep(CANCEL_RETRY_INTERVAL);
                }
                pending.fetch_sub(1, Ordering::AcqRel);
            }
        }
    }
}

struct MysqlConnection {
    owner: Owner,
    engine: DatabaseEngine,
    runtime: Handle,
    read_only: bool,
    state: Arc<ConnectionState>,
}

impl DatabaseConnection for MysqlConnection {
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
            MYSQL_CAPABILITIES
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
                sql::ensure_read_only(query.sql(), SqlDialect::MySql)?;
            } else {
                sql::ensure_single_statement(query.sql(), SqlDialect::MySql)?;
            }
            let permit = self.state.acquire()?;
            if self.state.closed.load(Ordering::Acquire) {
                return Err(Error::Unavailable);
            }
            wait_for_cancel_settle(self.state.pending_cancels.as_ref(), request).await?;
            let active = ActiveGuard::new(self.state.active.clone());
            let cancel = cancel_handle(
                self.state.cancel.clone(),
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
            let worker_state = self.state.clone();
            let worker_activity = activity.clone();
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
                    let connection = {
                        let mut connection =
                            self.state.connection.try_lock().map_err(lock_error)?;
                        connection.take()
                    };
                    drop(permit);
                    if let Some(connection) = connection {
                        let job = self.runtime.spawn_blocking(move || drop(connection));
                        let wait = {
                            let _entered = self.runtime.enter();
                            timeout_at(request.deadline().into(), job)
                        };
                        let _ = wait.await;
                    }
                    let _ = self.state.cancel.send(CancelMessage::Shutdown);
                    let canceller = {
                        let mut canceller =
                            self.state.canceller.lock().map_err(|_| Error::Internal)?;
                        canceller.take()
                    };
                    if let Some(canceller) = canceller {
                        let job = self.runtime.spawn_blocking(move || {
                            let _ = canceller.join();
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
    sender: tokio::sync::mpsc::UnboundedSender<CancelMessage>,
    pending: Arc<AtomicUsize>,
) -> CancelHandle {
    Arc::new(move || {
        pending.fetch_add(1, Ordering::AcqRel);
        if sender.send(CancelMessage::Query).is_err() {
            pending.fetch_sub(1, Ordering::AcqRel);
        }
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
        if let Some(meta) = meta {
            let _ = meta.send(Err(error));
        } else if let Some(rows) = rows {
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
    let mut connection = state.connection.try_lock().map_err(lock_error)?;
    let connection = connection.as_mut().ok_or(Error::Unavailable)?;
    let parameters = mysql_parameters(query.parameters())?;
    if matches!(&parameters, Params::Empty) {
        let mut result = connection
            .query_iter(query.sql())
            .map_err(query_error(activity))?;
        stream_result(&mut result, meta, rows, activity)
    } else {
        let mut result = connection
            .exec_iter(query.sql(), parameters)
            .map_err(query_error(activity))?;
        stream_result(&mut result, meta, rows, activity)
    }
}

fn stream_result<T: Protocol>(
    result: &mut mysql::QueryResult<'_, '_, '_, T>,
    meta: &mut Option<oneshot::Sender<Result<Started, Error>>>,
    rows: &mut Option<mpsc::Sender<Result<RowPage, Error>>>,
    activity: &QueryActivity,
) -> Result<(), Error> {
    let columns = result.columns();
    let columns = columns.as_ref();
    if columns.len() > MAX_COLUMNS {
        return Err(Error::ResourceExhausted);
    }
    let metadata = columns
        .iter()
        .map(|column| {
            Column::new(
                column.name_str().into_owned(),
                Some(column_type_name(column.column_type()).to_owned()),
            )
        })
        .collect::<Result<Vec<_>, _>>()?;
    if metadata.is_empty() {
        let affected = result.affected_rows();
        let last_insert_id = result
            .last_insert_id()
            .and_then(|value| i64::try_from(value).ok());
        send_started(
            meta,
            Started::Affected(UpdateResult::new(affected, last_insert_id)),
        )?;
        return Ok(());
    }
    send_started(meta, Started::Rows(metadata))?;
    let mut pages = PageBuilder::new();
    for row in result.by_ref() {
        activity.check()?;
        let row = row.map_err(query_error(activity))?;
        let row = row_from_mysql(&row)?;
        if let Some(page) = pages.push(row)? {
            send_page(rows, page, activity)?;
        }
    }
    send_page(rows, pages.finish()?, activity)?;
    Ok(())
}

fn mysql_parameters(parameters: &Parameters) -> Result<Params, Error> {
    match parameters {
        Parameters::None => Ok(Params::Empty),
        Parameters::Positional(values) if values.is_empty() => Ok(Params::Empty),
        Parameters::Positional(values) => Ok(Params::Positional(
            values.iter().map(mysql_parameter).collect(),
        )),
        Parameters::Named(_) => Err(Error::Unsupported),
    }
}

fn mysql_parameter(value: &Value) -> MySqlValue {
    match value {
        Value::Null => MySqlValue::NULL,
        Value::Integer(value) => MySqlValue::Int(*value),
        Value::Real(value) => MySqlValue::Double(*value),
        Value::Text(value) => MySqlValue::Bytes(value.as_bytes().to_vec()),
        Value::Bytes(value) => MySqlValue::Bytes(value.clone()),
        Value::Bool(value) => MySqlValue::Int(i64::from(*value)),
    }
}

fn row_from_mysql(row: &Row) -> Result<ResultRow, Error> {
    let columns = row.columns_ref();
    let mut values = Vec::with_capacity(row.len());
    for (index, column) in columns.iter().enumerate() {
        let value = row.as_ref(index).ok_or(Error::Internal)?;
        values.push(mysql_value(value, column)?);
    }
    ResultRow::new(values)
}

fn mysql_value(value: &MySqlValue, column: &MySqlColumn) -> Result<Value, Error> {
    match value {
        MySqlValue::NULL => Ok(Value::Null),
        MySqlValue::Int(value) => Ok(Value::Integer(*value)),
        MySqlValue::UInt(value) => match i64::try_from(*value) {
            Ok(value) => Ok(Value::Integer(value)),
            Err(_) => Ok(Value::Text(value.to_string())),
        },
        MySqlValue::Float(value) => Ok(Value::Real(f64::from(*value))),
        MySqlValue::Double(value) => Ok(Value::Real(*value)),
        MySqlValue::Bytes(bytes) => text_or_bytes(bytes, column),
        MySqlValue::Date(year, month, day, hour, minute, second, micros) => Ok(Value::Text(
            mysql_date(*year, *month, *day, *hour, *minute, *second, *micros),
        )),
        MySqlValue::Time(negative, days, hours, minutes, seconds, micros) => Ok(Value::Text(
            mysql_time(*negative, *days, *hours, *minutes, *seconds, *micros),
        )),
    }
}

fn text_or_bytes(bytes: &[u8], column: &MySqlColumn) -> Result<Value, Error> {
    use ColumnType::*;
    let ty = column.column_type();
    let unsigned = column.flags().contains(ColumnFlags::UNSIGNED_FLAG);
    let text = || std::str::from_utf8(bytes).map_err(|_| Error::Unsupported);
    match ty {
        MYSQL_TYPE_TINY | MYSQL_TYPE_SHORT | MYSQL_TYPE_LONG | MYSQL_TYPE_LONGLONG
        | MYSQL_TYPE_INT24 => {
            let text = text()?;
            if unsigned {
                let value = text.parse::<u64>().map_err(|_| Error::Unsupported)?;
                return match i64::try_from(value) {
                    Ok(value) => Ok(Value::Integer(value)),
                    Err(_) => Ok(Value::Text(value.to_string())),
                };
            }
            return text
                .parse::<i64>()
                .map(Value::Integer)
                .map_err(|_| Error::Unsupported);
        }
        MYSQL_TYPE_FLOAT | MYSQL_TYPE_DOUBLE => {
            return text()?
                .parse::<f64>()
                .map(Value::Real)
                .map_err(|_| Error::Unsupported);
        }
        MYSQL_TYPE_YEAR => {
            return text()?
                .parse::<i64>()
                .map(Value::Integer)
                .map_err(|_| Error::Unsupported);
        }
        MYSQL_TYPE_DECIMAL
        | MYSQL_TYPE_NEWDECIMAL
        | MYSQL_TYPE_JSON
        | MYSQL_TYPE_ENUM
        | MYSQL_TYPE_SET
        | MYSQL_TYPE_DATE
        | MYSQL_TYPE_NEWDATE
        | MYSQL_TYPE_TIME
        | MYSQL_TYPE_TIME2
        | MYSQL_TYPE_DATETIME
        | MYSQL_TYPE_DATETIME2
        | MYSQL_TYPE_TIMESTAMP
        | MYSQL_TYPE_TIMESTAMP2 => return Ok(Value::Text(text()?.to_owned())),
        MYSQL_TYPE_NULL => return Ok(Value::Null),
        _ => {}
    }
    let character = matches!(
        ty,
        MYSQL_TYPE_VARCHAR
            | MYSQL_TYPE_VAR_STRING
            | MYSQL_TYPE_STRING
            | MYSQL_TYPE_BLOB
            | MYSQL_TYPE_TINY_BLOB
            | MYSQL_TYPE_MEDIUM_BLOB
            | MYSQL_TYPE_LONG_BLOB
    ) && !column.flags().contains(ColumnFlags::BINARY_FLAG)
        && column.character_set() != 63;
    if !character {
        return Ok(Value::Bytes(bytes.to_vec()));
    }
    match std::str::from_utf8(bytes) {
        Ok(text) => Ok(Value::Text(text.to_owned())),
        Err(_) => Ok(Value::Bytes(bytes.to_vec())),
    }
}

fn mysql_date(
    year: u16,
    month: u8,
    day: u8,
    hour: u8,
    minute: u8,
    second: u8,
    micros: u32,
) -> String {
    if hour == 0 && minute == 0 && second == 0 && micros == 0 {
        format!("{year:04}-{month:02}-{day:02}")
    } else if micros == 0 {
        format!("{year:04}-{month:02}-{day:02} {hour:02}:{minute:02}:{second:02}")
    } else {
        format!("{year:04}-{month:02}-{day:02} {hour:02}:{minute:02}:{second:02}.{micros:06}")
    }
}

fn mysql_time(
    negative: bool,
    days: u32,
    hours: u8,
    minutes: u8,
    seconds: u8,
    micros: u32,
) -> String {
    let sign = if negative { "-" } else { "" };
    let hours = u64::from(days) * 24 + u64::from(hours);
    if micros == 0 {
        format!("{sign}{hours:02}:{minutes:02}:{seconds:02}")
    } else {
        format!("{sign}{hours:02}:{minutes:02}:{seconds:02}.{micros:06}")
    }
}

fn column_type_name(column_type: ColumnType) -> &'static str {
    use ColumnType::*;
    match column_type {
        MYSQL_TYPE_TINY => "TINYINT",
        MYSQL_TYPE_SHORT => "SMALLINT",
        MYSQL_TYPE_LONG => "INT",
        MYSQL_TYPE_LONGLONG => "BIGINT",
        MYSQL_TYPE_INT24 => "MEDIUMINT",
        MYSQL_TYPE_FLOAT => "FLOAT",
        MYSQL_TYPE_DOUBLE => "DOUBLE",
        MYSQL_TYPE_DECIMAL | MYSQL_TYPE_NEWDECIMAL => "DECIMAL",
        MYSQL_TYPE_TIMESTAMP | MYSQL_TYPE_TIMESTAMP2 => "TIMESTAMP",
        MYSQL_TYPE_DATE | MYSQL_TYPE_NEWDATE => "DATE",
        MYSQL_TYPE_TIME | MYSQL_TYPE_TIME2 => "TIME",
        MYSQL_TYPE_DATETIME | MYSQL_TYPE_DATETIME2 => "DATETIME",
        MYSQL_TYPE_YEAR => "YEAR",
        MYSQL_TYPE_VARCHAR => "VARCHAR",
        MYSQL_TYPE_BIT => "BIT",
        MYSQL_TYPE_JSON => "JSON",
        MYSQL_TYPE_ENUM => "ENUM",
        MYSQL_TYPE_SET => "SET",
        MYSQL_TYPE_TINY_BLOB => "TINYBLOB",
        MYSQL_TYPE_MEDIUM_BLOB => "MEDIUMBLOB",
        MYSQL_TYPE_LONG_BLOB => "LONGBLOB",
        MYSQL_TYPE_BLOB => "BLOB",
        MYSQL_TYPE_VAR_STRING => "VARSTRING",
        MYSQL_TYPE_STRING => "CHAR",
        MYSQL_TYPE_GEOMETRY => "GEOMETRY",
        MYSQL_TYPE_VECTOR => "VECTOR",
        MYSQL_TYPE_NULL => "NULL",
        _ => "UNKNOWN",
    }
}

fn lock_error<T>(error: std::sync::TryLockError<T>) -> Error {
    match error {
        std::sync::TryLockError::WouldBlock => Error::ResourceExhausted,
        std::sync::TryLockError::Poisoned(_) => Error::Internal,
    }
}

fn query_error<'a>(activity: &'a QueryActivity) -> impl FnOnce(MySqlError) -> Error + 'a {
    move |error| {
        let mapped = mysql_error(error);
        if matches!(mapped, Error::Cancelled | Error::DeadlineExceeded) {
            activity.check().err().unwrap_or(mapped)
        } else {
            mapped
        }
    }
}

fn mysql_error(error: MySqlError) -> Error {
    match error {
        MySqlError::IoError(_) | MySqlError::CodecError(_) | MySqlError::TlsError(_) => {
            Error::Unavailable
        }
        MySqlError::DriverError(error) => match error {
            DriverError::ConnectTimeout | DriverError::Timeout => Error::DeadlineExceeded,
            DriverError::MismatchedStmtParams(..)
            | DriverError::Params(_)
            | DriverError::MixedParams => Error::InvalidInput,
            DriverError::UnknownAuthPlugin(_)
            | DriverError::OldMysqlPasswordDisabled
            | DriverError::CleartextPluginDisabled
            | DriverError::ReadOnlyTransNotSupported => Error::Unsupported,
            _ => Error::Unavailable,
        },
        MySqlError::UrlError(_) => Error::InvalidInput,
        MySqlError::MySqlError(server) => mysql_server_error(server.code),
        MySqlError::FromValueError(_) | MySqlError::FromRowError(_) => Error::Internal,
    }
}

fn mysql_server_error(code: u16) -> Error {
    match code {
        1045 | 1698 | 3118 => Error::AuthenticationFailed,
        1044 | 1142 | 1143 | 1227 | 1290 | 1792 | 1836 => Error::PermissionDenied,
        1317 | 1927 => Error::Cancelled,
        1969 | 3024 => Error::DeadlineExceeded,
        1062 | 1213 | 1205 | 1451 | 1452 | 3819 | 4025 | 9004 => Error::Conflict,
        1049 | 1109 | 1146 => Error::NotFound,
        1052 | 1054 | 1064 | 1065 | 1046 | 1136 | 1210 | 1292 | 1366 | 3140 => Error::InvalidInput,
        1037 | 1114 | 1153 | 1203 | 1406 => Error::ResourceExhausted,
        1040 | 1053 | 1077 | 1129 | 1152 | 1154 | 1155 | 1156 | 1157 | 9001 | 9002 | 9005
        | 8027 => Error::Unavailable,
        1047 | 1235 | 1295 => Error::Unsupported,
        _ => Error::Internal,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn provider_routes_mysql_family_engines() {
        let runtime = tokio::runtime::Builder::new_current_thread()
            .build()
            .unwrap();
        let mysql = MysqlProvider::new(runtime.handle().clone());
        let mariadb = MysqlProvider::mariadb(runtime.handle().clone());
        let tidb = MysqlProvider::tidb(runtime.handle().clone());
        assert_eq!(mysql.engine(), DatabaseEngine::MySql);
        assert_eq!(mariadb.engine(), DatabaseEngine::MariaDb);
        assert_eq!(tidb.engine(), DatabaseEngine::TiDb);
        assert_eq!(
            MysqlProvider::for_engine(runtime.handle().clone(), DatabaseEngine::PostgreSql)
                .err()
                .unwrap(),
            Error::Unsupported
        );
        let capabilities = MysqlProvider::capabilities();
        assert!(capabilities.contains(DatabaseCapabilities::POSITIONAL_PARAMETERS));
        assert!(capabilities.contains(DatabaseCapabilities::STREAMING_RESULTS));
        assert!(capabilities.contains(DatabaseCapabilities::QUERY_CANCELLATION));
        assert!(capabilities.contains(DatabaseCapabilities::TRANSACTIONS));
        assert!(!capabilities.contains(DatabaseCapabilities::ROW_RETURNING));
        assert!(!capabilities.contains(DatabaseCapabilities::NAMED_PARAMETERS));
    }

    #[test]
    fn formats_mysql_date_and_time_values() {
        assert_eq!(mysql_date(2026, 12, 5, 0, 0, 0, 0), "2026-12-05");
        assert_eq!(
            mysql_date(2026, 12, 5, 13, 38, 1, 25),
            "2026-12-05 13:38:01.000025"
        );
        assert_eq!(mysql_time(false, 1, 2, 3, 4, 0), "26:03:04");
        assert_eq!(mysql_time(true, 0, 1, 2, 3, 5), "-01:02:03.000005");
    }

    #[test]
    fn maps_common_mysql_server_codes() {
        assert_eq!(mysql_server_error(1045), Error::AuthenticationFailed);
        assert_eq!(mysql_server_error(1317), Error::Cancelled);
        assert_eq!(mysql_server_error(3024), Error::DeadlineExceeded);
        assert_eq!(mysql_server_error(1062), Error::Conflict);
        assert_eq!(mysql_server_error(1146), Error::NotFound);
        assert_eq!(mysql_server_error(1064), Error::InvalidInput);
        assert_eq!(mysql_server_error(1406), Error::ResourceExhausted);
        assert_eq!(mysql_server_error(1290), Error::PermissionDenied);
        assert_eq!(mysql_server_error(9004), Error::Conflict);
    }
}
