// SPDX-License-Identifier: GPL-3.0-only

//! SQLite adapter for the database provider contract.

use std::{
    collections::BTreeSet,
    path::Path,
    sync::{
        Arc, Mutex,
        atomic::{AtomicBool, AtomicU64, Ordering},
    },
    time::{Duration, Instant},
};

use rusqlite::{
    Connection, OpenFlags, Statement, ToSql,
    types::{ToSqlOutput, Value as SqlValue, ValueRef},
};
use termera_domain::{CapabilityFuture, Error, Owner, RequestContext};
use termera_security::SecretBytes;
use tokio::{
    runtime::Handle,
    sync::{OwnedSemaphorePermit, Semaphore, mpsc, oneshot},
    time::timeout_at,
};

use crate::{
    CANCEL_POLL_INTERVAL, CancelHandle, Column, DatabaseCapabilities, DatabaseConnection,
    DatabaseEngine, DatabaseProfile, DatabaseProvider, MAX_BATCH_BYTES, MAX_BATCH_ROWS,
    MAX_COLUMNS, Parameters, Query, QueryActivity, QueryControl, QueryResult, Row, RowPage,
    RowStream, UpdateResult, Value,
};

const BUSY_TIMEOUT: Duration = Duration::from_millis(100);
const ROW_CHANNEL_CAPACITY: usize = 4;

const SQLITE_CAPABILITIES: DatabaseCapabilities = DatabaseCapabilities::POSITIONAL_PARAMETERS
    .union(DatabaseCapabilities::NAMED_PARAMETERS)
    .union(DatabaseCapabilities::STREAMING_RESULTS)
    .union(DatabaseCapabilities::QUERY_CANCELLATION)
    .union(DatabaseCapabilities::TRANSACTIONS)
    .union(DatabaseCapabilities::ROW_RETURNING)
    .union(DatabaseCapabilities::READ_ONLY_MODE);

/// SQLite provider. Opening a profile creates one connection; queries on that
/// connection share its session state and execute one at a time.
pub struct SqliteProvider {
    runtime: Handle,
}

impl SqliteProvider {
    pub fn new(runtime: Handle) -> Self {
        Self { runtime }
    }

    pub const fn capabilities() -> DatabaseCapabilities {
        SQLITE_CAPABILITIES
    }
}

impl DatabaseProvider for SqliteProvider {
    fn engine(&self) -> DatabaseEngine {
        DatabaseEngine::Sqlite
    }

    fn capabilities(&self) -> DatabaseCapabilities {
        SQLITE_CAPABILITIES
    }

    fn connect<'a>(
        &'a self,
        request: RequestContext<'a>,
        profile: &'a DatabaseProfile,
        credential: Option<&'a SecretBytes>,
    ) -> CapabilityFuture<'a, Box<dyn DatabaseConnection>> {
        Box::pin(async move {
            request.check()?;
            if profile.engine() != DatabaseEngine::Sqlite {
                return Err(Error::Unsupported);
            }
            if credential.is_some() {
                return Err(Error::InvalidInput);
            }
            let path = profile
                .endpoint()
                .path()
                .ok_or(Error::InvalidInput)?
                .to_owned();
            let read_only = profile.read_only();
            let create_if_missing = profile.create_if_missing();
            let deadline = request.deadline();
            let owner = request.owner();
            let runtime = self.runtime.clone();
            let job = runtime.spawn_blocking(move || {
                open_connection(&path, read_only, create_if_missing, deadline)
            });
            let wait = {
                let _entered = self.runtime.enter();
                timeout_at(deadline.into(), job)
            };
            let connection = wait
                .await
                .map_err(|_| Error::DeadlineExceeded)?
                .map_err(|_| Error::Internal)??;
            request.check()?;
            Ok(Box::new(SqliteConnection {
                owner,
                runtime: self.runtime.clone(),
                read_only,
                state: Arc::new(ConnectionState::new(connection)),
            }) as Box<dyn DatabaseConnection>)
        })
    }
}

fn open_connection(
    path: &Path,
    read_only: bool,
    create_if_missing: bool,
    deadline: Instant,
) -> Result<Connection, Error> {
    if Instant::now() >= deadline {
        return Err(Error::DeadlineExceeded);
    }
    let memory = path == Path::new(":memory:");
    if memory && read_only {
        return Err(Error::InvalidInput);
    }
    if !memory {
        match std::fs::metadata(path) {
            Ok(metadata) if !metadata.is_file() => return Err(Error::InvalidInput),
            Ok(_) => {}
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => {
                if !create_if_missing {
                    return Err(Error::NotFound);
                }
            }
            Err(error) if error.kind() == std::io::ErrorKind::PermissionDenied => {
                return Err(Error::PermissionDenied);
            }
            Err(_) => return Err(Error::Unavailable),
        }
    }

    let mut flags = OpenFlags::SQLITE_OPEN_NO_MUTEX;
    if read_only {
        flags |= OpenFlags::SQLITE_OPEN_READ_ONLY;
    } else {
        flags |= OpenFlags::SQLITE_OPEN_READ_WRITE;
        if create_if_missing {
            flags |= OpenFlags::SQLITE_OPEN_CREATE;
        }
    }
    let connection = if memory {
        Connection::open_in_memory_with_flags(flags)
    } else {
        Connection::open_with_flags(path, flags)
    }
    .map_err(sqlite_error)?;
    connection
        .busy_timeout(BUSY_TIMEOUT)
        .map_err(sqlite_error)?;
    connection
        .pragma_update(None, "foreign_keys", true)
        .map_err(sqlite_error)?;
    connection
        .pragma_update(None, "trusted_schema", false)
        .map_err(sqlite_error)?;
    if read_only {
        connection
            .pragma_update(None, "query_only", true)
            .map_err(sqlite_error)?;
    }
    Ok(connection)
}

struct ConnectionState {
    connection: Mutex<Connection>,
    queries: Arc<Semaphore>,
    current: Mutex<Option<(u64, QueryActivity)>>,
    next_query: AtomicU64,
    closed: AtomicBool,
}

impl ConnectionState {
    fn new(connection: Connection) -> Self {
        Self {
            connection: Mutex::new(connection),
            queries: Arc::new(Semaphore::new(1)),
            current: Mutex::new(None),
            next_query: AtomicU64::new(1),
            closed: AtomicBool::new(false),
        }
    }

    fn acquire(&self) -> Result<OwnedSemaphorePermit, Error> {
        self.queries
            .clone()
            .try_acquire_owned()
            .map_err(|_| Error::ResourceExhausted)
    }

    fn interrupt_handle(&self) -> Result<Arc<rusqlite::InterruptHandle>, Error> {
        let connection = self.connection.try_lock().map_err(lock_error)?;
        Ok(Arc::new(connection.get_interrupt_handle()))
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
        {
            activity.abandon();
        }
    }
}

struct SqliteConnection {
    owner: Owner,
    runtime: Handle,
    read_only: bool,
    state: Arc<ConnectionState>,
}

impl DatabaseConnection for SqliteConnection {
    fn engine(&self) -> DatabaseEngine {
        DatabaseEngine::Sqlite
    }

    fn capabilities(&self) -> DatabaseCapabilities {
        SQLITE_CAPABILITIES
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
            let permit = self.state.acquire()?;
            if self.state.closed.load(Ordering::Acquire) {
                return Err(Error::Unavailable);
            }
            let handle = self.state.interrupt_handle()?;
            let cancel: CancelHandle = {
                let handle = handle.clone();
                Arc::new(move || handle.interrupt())
            };
            let activity = QueryActivity::new(control.clone(), request.deadline(), cancel);
            let id = self.state.begin(activity.clone())?;
            if self.state.closed.load(Ordering::Acquire) {
                activity.abandon();
                self.state.finish(id);
                return Err(Error::Unavailable);
            }
            let (meta_tx, mut meta_rx) = oneshot::channel();
            let (row_tx, row_rx) = mpsc::channel(ROW_CHANNEL_CAPACITY);
            let (completion_tx, completion_rx) = oneshot::channel();
            let state = self.state.clone();
            let read_only = self.read_only;
            let worker_activity = activity.clone();
            let worker_state = state.clone();
            let job = self.runtime.spawn_blocking(move || {
                let finish = FinishGuard {
                    state: worker_state.clone(),
                    id,
                };
                run_query(
                    &worker_state,
                    &worker_activity,
                    read_only,
                    &query,
                    meta_tx,
                    row_tx,
                );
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
                    // Stop the producer before waiting for it. The guard would
                    // otherwise only abandon after this future returns.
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
                    drop(permit);
                    request.check()
                }
                Ok(Err(_)) => Err(Error::Internal),
                Err(_) => Err(Error::DeadlineExceeded),
            }
        })
    }
}

struct QueryGuard {
    activity: QueryActivity,
    armed: bool,
}

impl Drop for QueryGuard {
    fn drop(&mut self) {
        if self.armed {
            self.activity.abandon();
        }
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

enum Started {
    Rows(Vec<Column>),
    Affected(UpdateResult),
}

async fn wait_for_start(
    meta: &mut oneshot::Receiver<Result<Started, Error>>,
    activity: &QueryActivity,
    request: RequestContext<'_>,
) -> Result<Started, Error> {
    let mut tick = tokio::time::interval_at(
        tokio::time::Instant::now() + CANCEL_POLL_INTERVAL,
        CANCEL_POLL_INTERVAL,
    );
    let deadline = tokio::time::sleep_until(activity.deadline().into());
    tokio::pin!(deadline);
    loop {
        tokio::select! {
            result = &mut *meta => {
                return result.map_err(|_| Error::Internal)?;
            }
            _ = tick.tick() => {
                activity.check()?;
                request.check()?;
            }
            () = &mut deadline => {
                return Err(Error::DeadlineExceeded);
            }
        }
    }
}

fn run_query(
    state: &ConnectionState,
    activity: &QueryActivity,
    read_only: bool,
    query: &Query,
    meta: oneshot::Sender<Result<Started, Error>>,
    rows: mpsc::Sender<Result<RowPage, Error>>,
) {
    let mut meta = Some(meta);
    let mut rows = Some(rows);
    let result = execute_with_connection(state, activity, read_only, query, &mut meta, &mut rows);
    if let Err(error) = result {
        if let Some(meta) = meta.take() {
            let _ = meta.send(Err(error));
        } else if let Some(rows) = rows.take() {
            // A cancelled query already tells the stream why it stopped; a
            // genuine execution error must be delivered so the caller does not
            // mistake truncation for a complete result.
            if activity.check().is_err() {
                let _ = rows.try_send(Err(error));
            } else {
                let _ = rows.blocking_send(Err(error));
            }
        }
    }
}

fn execute_with_connection(
    state: &ConnectionState,
    activity: &QueryActivity,
    read_only: bool,
    query: &Query,
    meta: &mut Option<oneshot::Sender<Result<Started, Error>>>,
    rows: &mut Option<mpsc::Sender<Result<RowPage, Error>>>,
) -> Result<(), Error> {
    activity.check()?;
    let connection = state.connection.try_lock().map_err(lock_error)?;
    let remaining = activity
        .deadline()
        .checked_duration_since(Instant::now())
        .filter(|remaining| !remaining.is_zero())
        .ok_or(Error::DeadlineExceeded)?;
    connection
        .busy_timeout(remaining.min(BUSY_TIMEOUT))
        .map_err(sqlite_error)?;
    let mut statement = connection
        .prepare(query.sql())
        .map_err(query_error(activity))?;
    if read_only && !statement.readonly() {
        return Err(Error::PermissionDenied);
    }
    bind_parameters(&mut statement, query.parameters())?;

    let columns = statement.column_count();
    if columns == 0 {
        let changed = statement.raw_execute().map_err(query_error(activity))?;
        send_started(
            meta,
            Started::Affected(UpdateResult::new(
                changed as u64,
                Some(connection.last_insert_rowid()),
            )),
        )?;
        return Ok(());
    }
    if columns > MAX_COLUMNS {
        return Err(Error::ResourceExhausted);
    }
    let mut metadata = Vec::with_capacity(columns);
    for column in statement.columns() {
        metadata.push(Column::new(
            column.name().to_owned(),
            column.decl_type().map(str::to_owned),
        )?);
    }
    send_started(meta, Started::Rows(metadata))?;

    let mut sql_rows = statement.raw_query();
    let mut batch = Vec::new();
    let mut bytes = 0_usize;
    let mut pending: Option<Row> = None;
    loop {
        activity.check()?;
        let row = match pending.take() {
            Some(row) => row,
            None => match sql_rows.next().map_err(query_error(activity))? {
                Some(row) => row_from_sqlite(row, columns)?,
                None => {
                    send_page(rows, RowPage::new(batch, true)?, activity)?;
                    return Ok(());
                }
            },
        };
        let row_bytes = row.encoded_len();
        if !batch.is_empty()
            && (batch.len() >= MAX_BATCH_ROWS || bytes.saturating_add(row_bytes) > MAX_BATCH_BYTES)
        {
            send_page(
                rows,
                RowPage::new(std::mem::take(&mut batch), false)?,
                activity,
            )?;
            bytes = 0;
        }
        bytes = bytes.saturating_add(row_bytes);
        batch.push(row);
        if batch.len() >= MAX_BATCH_ROWS {
            match sql_rows.next().map_err(query_error(activity))? {
                Some(row) => pending = Some(row_from_sqlite(row, columns)?),
                None => {
                    send_page(rows, RowPage::new(batch, true)?, activity)?;
                    return Ok(());
                }
            }
        }
    }
}

fn send_started(
    meta: &mut Option<oneshot::Sender<Result<Started, Error>>>,
    started: Started,
) -> Result<(), Error> {
    meta.take()
        .ok_or(Error::Internal)?
        .send(Ok(started))
        .map_err(|_| Error::Cancelled)
}

fn send_page(
    rows: &mut Option<mpsc::Sender<Result<RowPage, Error>>>,
    page: RowPage,
    activity: &QueryActivity,
) -> Result<(), Error> {
    let sender = rows.as_ref().ok_or(Error::Internal)?;
    let mut item = Ok(page);
    loop {
        activity.check()?;
        match sender.try_send(item) {
            Ok(()) => return Ok(()),
            Err(mpsc::error::TrySendError::Full(returned)) => {
                item = returned;
                std::thread::sleep(CANCEL_POLL_INTERVAL);
            }
            Err(mpsc::error::TrySendError::Closed(_)) => return Err(Error::Cancelled),
        }
    }
}

fn bind_parameters(statement: &mut Statement<'_>, parameters: &Parameters) -> Result<(), Error> {
    match parameters {
        Parameters::None => {
            if statement.parameter_count() != 0 {
                return Err(Error::InvalidInput);
            }
        }
        Parameters::Positional(values) => {
            if values.len() != statement.parameter_count() {
                return Err(Error::InvalidInput);
            }
            for (index, value) in values.iter().enumerate() {
                statement
                    .raw_bind_parameter(index + 1, value)
                    .map_err(sqlite_error)?;
            }
        }
        Parameters::Named(values) => {
            let mut bound = BTreeSet::new();
            for (name, value) in values {
                let placeholder = format!(":{name}");
                let index = statement
                    .parameter_index(&placeholder)
                    .map_err(sqlite_error)?
                    .ok_or(Error::InvalidInput)?;
                statement
                    .raw_bind_parameter(index, value)
                    .map_err(sqlite_error)?;
                bound.insert(index);
            }
            if bound.len() != statement.parameter_count() {
                return Err(Error::InvalidInput);
            }
        }
    }
    Ok(())
}

fn row_from_sqlite(row: &rusqlite::Row<'_>, columns: usize) -> Result<Row, Error> {
    let mut values = Vec::with_capacity(columns);
    for index in 0..columns {
        let value = match row.get_ref(index).map_err(sqlite_error)? {
            ValueRef::Null => Value::Null,
            ValueRef::Integer(value) => Value::Integer(value),
            ValueRef::Real(value) => Value::Real(value),
            ValueRef::Text(bytes) => match std::str::from_utf8(bytes) {
                Ok(text) => Value::Text(text.to_owned()),
                Err(_) => Value::Bytes(bytes.to_vec()),
            },
            ValueRef::Blob(bytes) => Value::Bytes(bytes.to_vec()),
        };
        values.push(value);
    }
    Row::new(values)
}

fn lock_error<T>(error: std::sync::TryLockError<T>) -> Error {
    match error {
        std::sync::TryLockError::WouldBlock => Error::ResourceExhausted,
        std::sync::TryLockError::Poisoned(_) => Error::Internal,
    }
}

fn query_error<'a>(activity: &'a QueryActivity) -> impl FnOnce(rusqlite::Error) -> Error + 'a {
    move |error| {
        let mapped = sqlite_error(error);
        if mapped == Error::Cancelled {
            activity.check().err().unwrap_or(Error::Cancelled)
        } else {
            mapped
        }
    }
}

fn sqlite_error(error: rusqlite::Error) -> Error {
    match error {
        rusqlite::Error::QueryReturnedNoRows => Error::NotFound,
        rusqlite::Error::InvalidParameterName(_) | rusqlite::Error::InvalidParameterCount(..) => {
            Error::InvalidInput
        }
        rusqlite::Error::MultipleStatement => Error::Unsupported,
        rusqlite::Error::Empty | rusqlite::Error::SqlInputError { .. } => Error::InvalidInput,
        rusqlite::Error::SqliteFailure(error, _) => match error.code {
            rusqlite::ErrorCode::OperationInterrupted => Error::Cancelled,
            rusqlite::ErrorCode::DatabaseBusy
            | rusqlite::ErrorCode::DatabaseLocked
            | rusqlite::ErrorCode::CannotOpen => Error::Unavailable,
            rusqlite::ErrorCode::ReadOnly
            | rusqlite::ErrorCode::PermissionDenied
            | rusqlite::ErrorCode::AuthorizationForStatementDenied => Error::PermissionDenied,
            rusqlite::ErrorCode::ConstraintViolation => Error::Conflict,
            rusqlite::ErrorCode::DiskFull
            | rusqlite::ErrorCode::TooBig
            | rusqlite::ErrorCode::OutOfMemory => Error::ResourceExhausted,
            rusqlite::ErrorCode::NotADatabase
            | rusqlite::ErrorCode::DatabaseCorrupt
            | rusqlite::ErrorCode::SystemIoFailure => Error::Unavailable,
            rusqlite::ErrorCode::TypeMismatch
            | rusqlite::ErrorCode::ParameterOutOfRange
            | rusqlite::ErrorCode::ApiMisuse => Error::InvalidInput,
            rusqlite::ErrorCode::Unknown if error.extended_code == rusqlite::ffi::SQLITE_ERROR => {
                Error::InvalidInput
            }
            _ => Error::Internal,
        },
        _ => Error::Internal,
    }
}

impl ToSql for Value {
    fn to_sql(&self) -> rusqlite::Result<ToSqlOutput<'_>> {
        Ok(match self {
            Self::Null => ToSqlOutput::Borrowed(ValueRef::Null),
            Self::Integer(value) => ToSqlOutput::Borrowed(ValueRef::Integer(*value)),
            Self::Real(value) => ToSqlOutput::Borrowed(ValueRef::Real(*value)),
            Self::Text(value) => ToSqlOutput::Borrowed(ValueRef::Text(value.as_bytes())),
            Self::Bytes(value) => ToSqlOutput::Borrowed(ValueRef::Blob(value)),
            Self::Bool(value) => ToSqlOutput::Owned(SqlValue::Integer(if *value { 1 } else { 0 })),
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn memory_connection() -> Connection {
        Connection::open_in_memory().unwrap()
    }

    #[test]
    fn binds_positional_named_and_missing_parameters() {
        let connection = memory_connection();
        let mut statement = connection.prepare("SELECT ?1, :name, @other").unwrap();
        bind_parameters(
            &mut statement,
            &Parameters::Positional(vec![
                Value::Integer(1),
                Value::Text("two".into()),
                Value::Null,
            ]),
        )
        .unwrap();
        let mut rows = statement.raw_query();
        let row = rows.next().unwrap().unwrap();
        assert_eq!(row.get_ref(0).unwrap(), ValueRef::Integer(1));
        assert_eq!(row.get_ref(1).unwrap(), ValueRef::Text(b"two"));
        assert_eq!(row.get_ref(2).unwrap(), ValueRef::Null);

        let mut statement = connection.prepare("SELECT :name").unwrap();
        assert_eq!(
            bind_parameters(
                &mut statement,
                &Parameters::named([("other".into(), Value::Integer(1))]).unwrap()
            ),
            Err(Error::InvalidInput)
        );
        let mut statement = connection.prepare("SELECT :name").unwrap();
        assert_eq!(
            bind_parameters(&mut statement, &Parameters::None),
            Err(Error::InvalidInput)
        );
        let mut statement = connection.prepare("SELECT :name").unwrap();
        bind_parameters(
            &mut statement,
            &Parameters::named([("name".into(), Value::Text("ok".into()))]).unwrap(),
        )
        .unwrap();
    }

    #[test]
    fn maps_sqlite_failures_to_stable_domain_codes() {
        let connection = memory_connection();
        connection
            .execute("CREATE TABLE unique_value (value INTEGER UNIQUE)", [])
            .unwrap();
        connection
            .execute("INSERT INTO unique_value VALUES (1)", [])
            .unwrap();
        let conflict = connection
            .execute("INSERT INTO unique_value VALUES (1)", [])
            .unwrap_err();
        assert_eq!(sqlite_error(conflict), Error::Conflict);
        let syntax = connection.prepare("SELEC 1").unwrap_err();
        assert_eq!(sqlite_error(syntax), Error::InvalidInput);
        let multiple = connection.prepare("SELECT 1; SELECT 2").unwrap_err();
        assert_eq!(sqlite_error(multiple), Error::Unsupported);
        assert_eq!(
            sqlite_error(rusqlite::Error::QueryReturnedNoRows),
            Error::NotFound
        );
        assert_eq!(sqlite_error(rusqlite::Error::Empty), Error::InvalidInput);
        assert_eq!(
            sqlite_error(rusqlite::Error::InvalidParameterName(":x".into())),
            Error::InvalidInput
        );
        assert_eq!(
            sqlite_error(rusqlite::Error::InvalidParameterCount(1, 2)),
            Error::InvalidInput
        );
    }

    #[test]
    fn provider_reports_sqlite_capabilities() {
        let runtime = tokio::runtime::Builder::new_current_thread()
            .build()
            .unwrap();
        let provider = SqliteProvider::new(runtime.handle().clone());
        assert_eq!(provider.engine(), DatabaseEngine::Sqlite);
        let capabilities = provider.capabilities();
        assert!(capabilities.contains(DatabaseCapabilities::POSITIONAL_PARAMETERS));
        assert!(capabilities.contains(DatabaseCapabilities::QUERY_CANCELLATION));
        assert!(capabilities.contains(DatabaseCapabilities::STREAMING_RESULTS));
        assert!(capabilities.contains(DatabaseCapabilities::READ_ONLY_MODE));
    }
}
