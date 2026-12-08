// SPDX-License-Identifier: GPL-3.0-only

//! MongoDB adapter over OP_MSG.
//!
//! A query is one MongoDB command encoded as a JSON object, for example:
//!
//! ```text
//! {"find":"items","filter":{"active":true},"batchSize":256}
//! ```
//!
//! The profile database is added as `$db`. Extended JSON values such as
//! `{"$oid":"..."}` and `{"$numberLong":"..."}` are accepted. Command replies
//! with a cursor are streamed through `getMore`; write commands report affected
//! rows. A read-only profile restricts commands and rejects `$out`/`$merge`
//! aggregation stages.

mod bson;
mod scram;

use std::{
    fmt,
    path::PathBuf,
    sync::{
        Arc, Mutex,
        atomic::{AtomicBool, Ordering},
    },
    time::Instant,
};

use chrono::{DateTime, Utc};
use termera_domain::{CapabilityFuture, Error, Owner, RequestContext};
use termera_security::SecretBytes;
use tokio::{
    runtime::Handle,
    sync::{OwnedSemaphorePermit, Semaphore, mpsc, oneshot},
    time::timeout_at,
};

use crate::{
    Column, DatabaseCapabilities, DatabaseConnection, DatabaseEngine, DatabaseProfile,
    DatabaseProvider, MAX_CELL_BYTES, MAX_COLUMNS, Parameters, Query, QueryActivity, QueryControl,
    QueryResult, Row, RowPage, RowStream, Value,
    net::Socket,
    stream::{PageBuilder, QueryGuard, Started, send_page, send_started, wait_for_start},
};

use bson::{Bson, Document};
use scram::ScramClient;

const MONGO_CAPABILITIES: DatabaseCapabilities = DatabaseCapabilities::STREAMING_RESULTS
    .union(DatabaseCapabilities::QUERY_CANCELLATION)
    .union(DatabaseCapabilities::READ_ONLY_MODE);

const OP_MSG: i32 = 2013;
const MAX_MESSAGE_BYTES: usize = 16 * 1024 * 1024;
const MAX_RESULT_ROWS: usize = 100_000;
const ROW_CHANNEL_CAPACITY: usize = 4;

/// MongoDB provider.
pub struct MongoProvider {
    runtime: Handle,
}

impl MongoProvider {
    pub fn new(runtime: Handle) -> Self {
        Self { runtime }
    }

    pub const fn capabilities() -> DatabaseCapabilities {
        MONGO_CAPABILITIES
    }
}

impl DatabaseProvider for MongoProvider {
    fn engine(&self) -> DatabaseEngine {
        DatabaseEngine::MongoDb
    }

    fn capabilities(&self) -> DatabaseCapabilities {
        MONGO_CAPABILITIES
    }

    fn connect<'a>(
        &'a self,
        request: RequestContext<'a>,
        profile: &'a DatabaseProfile,
        credential: Option<&'a SecretBytes>,
    ) -> CapabilityFuture<'a, Box<dyn DatabaseConnection>> {
        Box::pin(async move {
            request.check()?;
            if profile.engine() != DatabaseEngine::MongoDb {
                return Err(Error::Unsupported);
            }
            let (host, port, tls) = match profile.endpoint() {
                crate::DatabaseEndpoint::Network { host, port, tls } => {
                    (host.clone(), port.get(), *tls)
                }
                crate::DatabaseEndpoint::File { .. } => return Err(Error::InvalidInput),
            };
            if tls == crate::DatabaseTls::Disabled && profile.tls_root().is_some() {
                return Err(Error::InvalidInput);
            }
            let secret = match credential {
                Some(secret) => Some(
                    std::str::from_utf8(secret.as_bytes())
                        .map_err(|_| Error::InvalidInput)?
                        .to_owned(),
                ),
                None => None,
            };
            let username = profile.username().map(str::to_owned);
            match (&username, &secret) {
                (Some(_), None) => return Err(Error::AuthenticationFailed),
                (None, Some(_)) => return Err(Error::InvalidInput),
                _ => {}
            }
            if !valid_database(profile.database()) {
                return Err(Error::InvalidInput);
            }
            let config = MongoConfig {
                host,
                port,
                tls,
                tls_root: profile.tls_root().map(PathBuf::from),
                database: profile.database().to_owned(),
                username,
                secret,
            };
            let deadline = request.deadline();
            let owner = request.owner();
            let connect_config = config.clone();
            let job = self
                .runtime
                .spawn_blocking(move || MongoClient::open(&connect_config, deadline));
            let wait = {
                let _entered = self.runtime.enter();
                timeout_at(deadline.into(), job)
            };
            let client = wait
                .await
                .map_err(|_| Error::DeadlineExceeded)?
                .map_err(|_| Error::Internal)??;
            request.check()?;
            Ok(Box::new(MongoConnection {
                owner,
                runtime: self.runtime.clone(),
                state: Arc::new(MongoState::new(config, profile.read_only(), client)),
            }) as Box<dyn DatabaseConnection>)
        })
    }
}

#[derive(Clone)]
struct MongoConfig {
    host: String,
    port: u16,
    tls: crate::DatabaseTls,
    tls_root: Option<PathBuf>,
    database: String,
    username: Option<String>,
    secret: Option<String>,
}

impl fmt::Debug for MongoConfig {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter
            .debug_struct("MongoConfig")
            .field("host", &self.host)
            .field("port", &self.port)
            .field("tls", &self.tls)
            .field("database", &self.database)
            .field("username", &self.username)
            .finish_non_exhaustive()
    }
}

struct MongoState {
    config: MongoConfig,
    read_only: bool,
    client: Mutex<Option<MongoClient>>,
    current: Mutex<Option<QueryActivity>>,
    queries: Arc<Semaphore>,
    closed: AtomicBool,
}

impl MongoState {
    fn new(config: MongoConfig, read_only: bool, client: MongoClient) -> Self {
        Self {
            config,
            read_only,
            client: Mutex::new(Some(client)),
            current: Mutex::new(None),
            queries: Arc::new(Semaphore::new(1)),
            closed: AtomicBool::new(false),
        }
    }

    fn acquire(&self) -> Result<OwnedSemaphorePermit, Error> {
        self.queries
            .clone()
            .try_acquire_owned()
            .map_err(|_| Error::ResourceExhausted)
    }

    fn begin(&self, activity: QueryActivity) -> Result<(), Error> {
        let mut current = self.current.lock().map_err(|_| Error::Internal)?;
        if current.is_some() {
            return Err(Error::ResourceExhausted);
        }
        *current = Some(activity);
        Ok(())
    }

    fn finish(&self) {
        if let Ok(mut current) = self.current.lock() {
            *current = None;
        }
    }

    fn interrupt_current(&self) {
        if let Ok(current) = self.current.lock()
            && let Some(activity) = current.as_ref()
            && !activity.is_completed()
        {
            activity.abandon();
        }
    }
}

struct MongoConnection {
    owner: Owner,
    runtime: Handle,
    state: Arc<MongoState>,
}

impl DatabaseConnection for MongoConnection {
    fn engine(&self) -> DatabaseEngine {
        DatabaseEngine::MongoDb
    }

    fn capabilities(&self) -> DatabaseCapabilities {
        MONGO_CAPABILITIES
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
            if !matches!(query.parameters(), Parameters::None) {
                return Err(Error::Unsupported);
            }
            let mut command = bson::parse_command(query.sql())?;
            if command.iter().any(|(key, _)| key == "$db") {
                return Err(Error::InvalidInput);
            }
            ensure_command_policy(&command, self.state.read_only)?;
            command.push((
                "$db".into(),
                Bson::String(self.state.config.database.clone()),
            ));
            let permit = self.state.acquire()?;
            let activity = QueryActivity::new(control.clone(), request.deadline(), Arc::new(|| ()));
            self.state.begin(activity.clone())?;
            let (meta_tx, mut meta_rx) = oneshot::channel();
            let (row_tx, row_rx) = mpsc::channel(ROW_CHANNEL_CAPACITY);
            let (completion_tx, completion_rx) = oneshot::channel();
            let state = self.state.clone();
            let worker_activity = activity.clone();
            let job = self.runtime.spawn_blocking(move || {
                run_query(&state, &command, &worker_activity, meta_tx, row_tx);
                state.finish();
                drop(permit);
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
            let wait = timeout_at(
                request.deadline().into(),
                self.state.queries.clone().acquire_owned(),
            );
            match wait.await {
                Ok(Ok(permit)) => {
                    self.state.interrupt_current();
                    let client = {
                        let mut client = self
                            .state
                            .client
                            .try_lock()
                            .map_err(|_| Error::ResourceExhausted)?;
                        client.take()
                    };
                    drop(permit);
                    if let Some(client) = client {
                        client.socket.shutdown();
                    }
                    request.check()
                }
                Ok(Err(_)) => Err(Error::Internal),
                Err(_) => Err(Error::DeadlineExceeded),
            }
        })
    }
}

fn run_query(
    state: &MongoState,
    command: &Document,
    activity: &QueryActivity,
    meta: oneshot::Sender<Result<Started, Error>>,
    rows: mpsc::Sender<Result<RowPage, Error>>,
) {
    let mut meta = Some(meta);
    let mut rows = Some(rows);
    let result = execute_with_client(state, command, activity, &mut meta, &mut rows);
    if let Err(error) = result {
        if needs_reconnect(error)
            && let Ok(mut client) = state.client.lock()
        {
            client.take();
        }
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

fn execute_with_client(
    state: &MongoState,
    command: &Document,
    activity: &QueryActivity,
    meta: &mut Option<oneshot::Sender<Result<Started, Error>>>,
    rows: &mut Option<mpsc::Sender<Result<RowPage, Error>>>,
) -> Result<(), Error> {
    let mut client = state
        .client
        .try_lock()
        .map_err(|_| Error::ResourceExhausted)?;
    if client.is_none() {
        let opened = MongoClient::open(&state.config, activity.deadline())?;
        *client = Some(opened);
    }
    let client = client.as_mut().ok_or(Error::Internal)?;
    let reply = client.command(command, activity)?;
    if let Some(cursor) = reply
        .iter()
        .find(|(key, _)| key == "cursor")
        .map(|(_, value)| value)
    {
        cursor_result(client, command, cursor, activity, meta, rows)
    } else if let Some(update) = write_result(command, &reply) {
        send_started(meta, Started::Affected(update))?;
        Ok(())
    } else {
        scalar_result(command, reply, activity, meta, rows)
    }
}

fn cursor_result(
    client: &mut MongoClient,
    command: &Document,
    cursor: &Bson,
    activity: &QueryActivity,
    meta: &mut Option<oneshot::Sender<Result<Started, Error>>>,
    rows: &mut Option<mpsc::Sender<Result<RowPage, Error>>>,
) -> Result<(), Error> {
    let Bson::Document(cursor) = cursor else {
        return Err(Error::Unavailable);
    };
    let mut id = cursor_value(cursor, "id")
        .and_then(Bson::as_i64)
        .unwrap_or(0);
    let namespace = cursor_value(cursor, "ns")
        .and_then(Bson::as_str)
        .unwrap_or_default();
    let collection = namespace
        .split_once('.')
        .map(|(_, collection)| collection)
        .or_else(|| command_collection(command))
        .unwrap_or_default()
        .to_owned();
    let columns = vec![
        Column::new("_id", None)?,
        Column::new("document", Some("object".into()))?,
    ];
    send_started(meta, Started::Rows(columns))?;
    let mut pages = PageBuilder::new();
    let mut count = 0_usize;
    let mut batch = cursor_value(cursor, "firstBatch")
        .cloned()
        .unwrap_or(Bson::Array(Vec::new()));
    loop {
        let Bson::Array(documents) = batch else {
            return Err(Error::Unavailable);
        };
        for document in documents {
            activity.check()?;
            count += 1;
            if count > MAX_RESULT_ROWS {
                return Err(Error::ResourceExhausted);
            }
            let Bson::Document(document) = document else {
                return Err(Error::Unavailable);
            };
            let id_value = document
                .iter()
                .find(|(key, _)| key == "_id")
                .map(|(_, value)| bson_value(value))
                .unwrap_or(Value::Null);
            let text = bson::document_to_text(&document);
            if text.len() > MAX_CELL_BYTES {
                return Err(Error::ResourceExhausted);
            }
            let row = Row::new(vec![id_value, Value::Text(text)])?;
            if let Some(page) = pages.push(row)? {
                send_page(rows, page, activity)?;
            }
        }
        if id == 0 {
            break;
        }
        let get_more = vec![
            ("getMore".into(), Bson::Int64(id)),
            ("collection".into(), Bson::String(collection.clone())),
            ("batchSize".into(), Bson::Int32(256)),
            ("$db".into(), Bson::String(database_of(command).to_owned())),
        ];
        let reply = client.command(&get_more, activity)?;
        let Some(cursor) = reply
            .iter()
            .find(|(key, _)| key == "cursor")
            .map(|(_, value)| value)
        else {
            return Err(Error::Unavailable);
        };
        let Bson::Document(cursor) = cursor else {
            return Err(Error::Unavailable);
        };
        id = cursor_value(cursor, "id")
            .and_then(Bson::as_i64)
            .unwrap_or(0);
        batch = cursor_value(cursor, "nextBatch")
            .cloned()
            .unwrap_or(Bson::Array(Vec::new()));
    }
    send_page(rows, pages.finish()?, activity)
}

fn scalar_result(
    command: &Document,
    reply: Document,
    activity: &QueryActivity,
    meta: &mut Option<oneshot::Sender<Result<Started, Error>>>,
    rows: &mut Option<mpsc::Sender<Result<RowPage, Error>>>,
) -> Result<(), Error> {
    let name = command_name(command).unwrap_or_default();
    if name == "count" || name == "distinct" {
        if let Some(values) = reply
            .iter()
            .find(|(key, _)| key == "values")
            .map(|(_, value)| value)
        {
            let Bson::Array(values) = values else {
                return Err(Error::Unavailable);
            };
            let values = values
                .iter()
                .map(|value| Row::new(vec![bson_value(value)]))
                .collect::<Result<Vec<_>, _>>()?;
            return send_materialized(
                meta,
                rows,
                vec![Column::new("value", None)?],
                values,
                activity,
            );
        }
        if let Some(integer) = reply
            .iter()
            .find(|(key, _)| key == "n")
            .and_then(|(_, value)| value.as_i64())
        {
            return send_materialized(
                meta,
                rows,
                vec![Column::new("n", Some("int64".into()))?],
                vec![Row::new(vec![Value::Integer(integer)])?],
                activity,
            );
        }
    }
    let mut fields = reply
        .into_iter()
        .filter(|(key, _)| !is_metadata(key))
        .collect::<Vec<_>>();
    fields.sort_by(|(left, _), (right, _)| left.cmp(right));
    if fields.len() > MAX_COLUMNS {
        return Err(Error::ResourceExhausted);
    }
    if fields.is_empty() {
        return send_started(meta, Started::Affected(crate::UpdateResult::new(0, None)));
    }
    let columns = fields
        .iter()
        .map(|(key, _)| Column::new(key.clone(), None))
        .collect::<Result<Vec<_>, _>>()?;
    let values = fields.iter().map(|(_, value)| bson_value(value)).collect();
    send_materialized(meta, rows, columns, vec![Row::new(values)?], activity)
}

fn send_materialized(
    meta: &mut Option<oneshot::Sender<Result<Started, Error>>>,
    rows: &mut Option<mpsc::Sender<Result<RowPage, Error>>>,
    columns: Vec<Column>,
    materialized: Vec<Row>,
    activity: &QueryActivity,
) -> Result<(), Error> {
    activity.check()?;
    send_started(meta, Started::Rows(columns))?;
    let mut pages = PageBuilder::new();
    for row in materialized {
        if let Some(page) = pages.push(row)? {
            send_page(rows, page, activity)?;
        }
    }
    send_page(rows, pages.finish()?, activity)
}

fn write_result(command: &Document, reply: &Document) -> Option<crate::UpdateResult> {
    let name = command_name(command)?;
    if !matches!(name.as_str(), "insert" | "update" | "delete") {
        return None;
    }
    let count = reply
        .iter()
        .find(|(key, _)| key == "nModified" || key == "n")
        .and_then(|(_, value)| value.as_i64())
        .unwrap_or(0);
    Some(crate::UpdateResult::new(u64::try_from(count).ok()?, None))
}

fn cursor_value<'a>(document: &'a Document, key: &str) -> Option<&'a Bson> {
    document
        .iter()
        .find(|(name, _)| name == key)
        .map(|(_, value)| value)
}

fn command_name(command: &Document) -> Option<String> {
    command.first().map(|(key, _)| key.to_ascii_lowercase())
}

fn command_collection(command: &Document) -> Option<&str> {
    command.first().and_then(|(_, value)| value.as_str())
}

fn database_of(command: &Document) -> &str {
    command
        .iter()
        .find(|(key, _)| key == "$db")
        .and_then(|(_, value)| value.as_str())
        .unwrap_or("admin")
}

fn is_metadata(key: &str) -> bool {
    matches!(
        key,
        "ok" | "operationTime"
            | "$clusterTime"
            | "electionId"
            | "$gleStats"
            | "lastCommittedOpTime"
            | "readOnly"
            | "logicalSessionTimeoutMinutes"
            | "clusterTime"
            | "$db"
    )
}

fn bson_value(value: &Bson) -> Value {
    match value {
        Bson::Null => Value::Null,
        Bson::Bool(value) => Value::Bool(*value),
        Bson::Int32(value) => Value::Integer(i64::from(*value)),
        Bson::Int64(value) => Value::Integer(*value),
        Bson::Double(value) => Value::Real(*value),
        Bson::String(value) => Value::Text(value.clone()),
        Bson::ObjectId(value) => Value::Text(object_id(value)),
        Bson::Binary(value) => Value::Bytes(value.clone()),
        Bson::DateTime(value) => Value::Text(
            DateTime::<Utc>::from_timestamp_millis(*value)
                .map(|value| value.to_rfc3339())
                .unwrap_or_else(|| value.to_string()),
        ),
        other => Value::Text(other.to_json().to_string()),
    }
}

fn object_id(bytes: &[u8; 12]) -> String {
    let mut text = String::with_capacity(24);
    for byte in bytes {
        text.push_str(&format!("{byte:02x}"));
    }
    text
}

fn valid_database(name: &str) -> bool {
    !name.is_empty()
        && name.len() <= 63
        && !name.chars().any(|character| {
            matches!(
                character,
                '/' | '\\' | '.' | '"' | '$' | '*' | '<' | '>' | ':' | '|' | '?' | '\0'
            )
        })
}

fn needs_reconnect(error: Error) -> bool {
    matches!(
        error,
        Error::Cancelled | Error::DeadlineExceeded | Error::Unavailable | Error::Internal
    )
}

fn ensure_command_policy(command: &Document, read_only: bool) -> Result<(), Error> {
    let name = command_name(command).ok_or(Error::InvalidInput)?;
    if name.starts_with('$') {
        return Err(Error::InvalidInput);
    }
    if read_only {
        let allowed = [
            "aggregate",
            "collstats",
            "count",
            "dbstats",
            "distinct",
            "explain",
            "find",
            "getmore",
            "hello",
            "ismaster",
            "listcollections",
            "listindexes",
            "listsearchindexes",
            "ping",
        ];
        if !allowed.contains(&name.as_str()) {
            return Err(Error::PermissionDenied);
        }
        if name == "aggregate" {
            reject_writing_pipeline(command)?;
        }
        if name == "explain"
            && let Some((_, Bson::Document(nested))) =
                command.iter().find(|(key, _)| key == "explain")
        {
            ensure_command_policy(nested, true)?;
        }
        return Ok(());
    }
    let forbidden = [
        "applyops",
        "cleanup",
        "clone",
        "clonecollection",
        "clonecollectionascapped",
        "clonedb",
        "compact",
        "configurefailpoint",
        "dropallusersfromdatabase",
        "replsetinitiate",
        "replsetreconfig",
        "setparameter",
        "shutdown",
    ];
    if forbidden.contains(&name.as_str()) {
        return Err(Error::PermissionDenied);
    }
    Ok(())
}

fn reject_writing_pipeline(command: &Document) -> Result<(), Error> {
    let Some((_, Bson::Array(pipeline))) = command.iter().find(|(key, _)| key == "pipeline") else {
        return Ok(());
    };
    for stage in pipeline {
        let Bson::Document(stage) = stage else {
            continue;
        };
        if stage
            .iter()
            .any(|(key, _)| key == "$out" || key == "$merge")
        {
            return Err(Error::PermissionDenied);
        }
    }
    Ok(())
}

struct MongoClient {
    socket: Socket,
    next_id: i32,
}

impl MongoClient {
    fn open(config: &MongoConfig, deadline: Instant) -> Result<Self, Error> {
        let activity = QueryActivity::new(QueryControl::new(), deadline, Arc::new(|| ()));
        let socket = Socket::connect(
            &config.host,
            config.port,
            config.tls,
            config.tls_root.as_deref(),
            deadline,
        )?;
        let mut client = Self { socket, next_id: 1 };
        let hello = vec![
            ("hello".into(), Bson::Int32(1)),
            ("helloOk".into(), Bson::Bool(true)),
            ("$db".into(), Bson::String("admin".into())),
        ];
        if client.command(&hello, &activity).is_err() {
            let is_master = vec![
                ("isMaster".into(), Bson::Int32(1)),
                ("$db".into(), Bson::String("admin".into())),
            ];
            client.command(&is_master, &activity)?;
        }
        if let (Some(username), Some(secret)) = (&config.username, &config.secret) {
            client.authenticate(username, secret.as_bytes(), &activity)?;
        }
        Ok(client)
    }

    fn command(
        &mut self,
        document: &Document,
        activity: &QueryActivity,
    ) -> Result<Document, Error> {
        let encoded = bson::encode_document(document)?;
        let length = 16_usize
            .checked_add(4)
            .and_then(|value| value.checked_add(1))
            .and_then(|value| value.checked_add(encoded.len()))
            .ok_or(Error::ResourceExhausted)?;
        if length > MAX_MESSAGE_BYTES {
            return Err(Error::ResourceExhausted);
        }
        let length = i32::try_from(length).map_err(|_| Error::ResourceExhausted)?;
        self.next_id = self.next_id.wrapping_add(1);
        let mut header = Vec::with_capacity(21);
        header.extend_from_slice(&length.to_le_bytes());
        header.extend_from_slice(&self.next_id.to_le_bytes());
        header.extend_from_slice(&0_i32.to_le_bytes());
        header.extend_from_slice(&OP_MSG.to_le_bytes());
        header.extend_from_slice(&0_u32.to_le_bytes());
        header.push(0);
        self.socket.write_all(&header)?;
        self.socket.write_all(&encoded)?;
        let mut reply_header = [0_u8; 16];
        self.socket.read_exact(&mut reply_header, activity)?;
        let reply_length = i32::from_le_bytes(
            reply_header[..4]
                .try_into()
                .map_err(|_| Error::Unavailable)?,
        );
        if !(16..=MAX_MESSAGE_BYTES as i32).contains(&reply_length) {
            return Err(Error::Unavailable);
        }
        let opcode = i32::from_le_bytes(
            reply_header[12..16]
                .try_into()
                .map_err(|_| Error::Unavailable)?,
        );
        if opcode != OP_MSG {
            return Err(Error::Unsupported);
        }
        let mut body = vec![0_u8; reply_length as usize - 16];
        self.socket.read_exact(&mut body, activity)?;
        let document = decode_message(&body)?;
        check_reply(&document)?;
        Ok(document)
    }

    fn authenticate(
        &mut self,
        username: &str,
        secret: &[u8],
        activity: &QueryActivity,
    ) -> Result<(), Error> {
        let nonce = scram::nonce()?;
        let mut scram = ScramClient::new(username, secret, &nonce)?;
        let start = vec![
            ("saslStart".into(), Bson::Int32(1)),
            ("mechanism".into(), Bson::String("SCRAM-SHA-256".into())),
            ("payload".into(), Bson::Binary(scram.first_message())),
            ("autoAuthorize".into(), Bson::Int32(1)),
            (
                "options".into(),
                Bson::Document(vec![("skipEmptyExchange".into(), Bson::Bool(true))]),
            ),
            ("$db".into(), Bson::String("admin".into())),
        ];
        let reply = self.command(&start, activity)?;
        let conversation = reply
            .iter()
            .find(|(key, _)| key == "conversationId")
            .and_then(|(_, value)| value.as_i64())
            .ok_or(Error::AuthenticationFailed)?;
        let mut message = payload(&reply)?;
        let mut rounds = 0_usize;
        loop {
            if message.starts_with(b"v=") || message.starts_with(b"e=") {
                scram.verify(&message)?;
                return Ok(());
            }
            rounds += 1;
            if rounds > 3 {
                return Err(Error::AuthenticationFailed);
            }
            message = scram.continue_message(&message)?;
            let continue_command = vec![
                ("saslContinue".into(), Bson::Int32(1)),
                ("conversationId".into(), Bson::Int64(conversation)),
                ("payload".into(), Bson::Binary(message)),
                ("$db".into(), Bson::String("admin".into())),
            ];
            let reply = self.command(&continue_command, activity)?;
            let done = reply_done(&reply);
            message = payload(&reply)?;
            if message.is_empty() && done {
                return Err(Error::AuthenticationFailed);
            }
        }
    }
}

fn decode_message(body: &[u8]) -> Result<Document, Error> {
    if body.len() < 5 {
        return Err(Error::Unavailable);
    }
    let mut position = 4;
    while position < body.len() {
        let kind = body[position];
        position += 1;
        match kind {
            0 => return bson::decode_document_at(body, &mut position),
            1 => {
                let size = i32::from_le_bytes(
                    body.get(position..position + 4)
                        .ok_or(Error::Unavailable)?
                        .try_into()
                        .map_err(|_| Error::Unavailable)?,
                );
                if size < 5 {
                    return Err(Error::Unavailable);
                }
                let end = position
                    .checked_add(size as usize)
                    .ok_or(Error::Unavailable)?;
                if end > body.len() {
                    return Err(Error::Unavailable);
                }
                position = end;
            }
            _ => return Err(Error::Unsupported),
        }
    }
    Err(Error::Unavailable)
}

fn check_reply(document: &Document) -> Result<(), Error> {
    let ok = document
        .iter()
        .find(|(key, _)| key == "ok")
        .map(|(_, value)| match value {
            Bson::Double(value) => *value == 1.0,
            Bson::Int32(value) => *value == 1,
            Bson::Int64(value) => *value == 1,
            Bson::Bool(value) => *value,
            _ => false,
        })
        .unwrap_or(false);
    if !ok {
        let code = document
            .iter()
            .find(|(key, _)| key == "code")
            .and_then(|(_, value)| value.as_i64())
            .unwrap_or(0);
        return Err(mongo_error(code));
    }
    if let Some((_, Bson::Array(errors))) = document
        .iter()
        .find(|(key, _)| key == "writeErrors")
        && let Some(Bson::Document(error)) = errors.first()
    {
        let code = error
            .iter()
            .find(|(key, _)| key == "code")
            .and_then(|(_, value)| value.as_i64())
            .unwrap_or(0);
        return Err(mongo_error(code));
    }
    if let Some((_, Bson::Document(error))) = document
        .iter()
        .find(|(key, _)| key == "writeConcernError")
    {
        let code = error
            .iter()
            .find(|(key, _)| key == "code")
            .and_then(|(_, value)| value.as_i64())
            .unwrap_or(0);
        return Err(mongo_error(code));
    }
    Ok(())
}

fn reply_done(document: &Document) -> bool {
    document
        .iter()
        .find(|(key, _)| key == "done")
        .is_some_and(|(_, value)| matches!(value, Bson::Bool(true)))
}

fn payload(document: &Document) -> Result<Vec<u8>, Error> {
    document
        .iter()
        .find(|(key, _)| key == "payload")
        .and_then(|(_, value)| match value {
            Bson::Binary(value) => Some(value.clone()),
            _ => None,
        })
        .ok_or(Error::AuthenticationFailed)
}

fn mongo_error(code: i64) -> Error {
    match code {
        11 | 18 => Error::AuthenticationFailed,
        13 => Error::PermissionDenied,
        50 => Error::DeadlineExceeded,
        11600 => Error::Cancelled,
        24 | 112 | 11000 => Error::Conflict,
        // Only NamespaceNotFound is a tolerated cleanup condition.
        26 => Error::NotFound,
        7 | 43 => Error::Unavailable,
        2 | 9 | 14 | 121 => Error::InvalidInput,
        6 | 89 | 91 | 9001 | 10107 => Error::Unavailable,
        _ => Error::Internal,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn provider_reports_mongodb_capabilities() {
        let runtime = tokio::runtime::Builder::new_current_thread()
            .build()
            .unwrap();
        let provider = MongoProvider::new(runtime.handle().clone());
        assert_eq!(provider.engine(), DatabaseEngine::MongoDb);
        assert!(
            provider
                .capabilities()
                .contains(DatabaseCapabilities::STREAMING_RESULTS)
        );
        assert!(
            provider
                .capabilities()
                .contains(DatabaseCapabilities::QUERY_CANCELLATION)
        );
        assert!(
            !provider
                .capabilities()
                .contains(DatabaseCapabilities::TRANSACTIONS)
        );
    }

    #[test]
    fn read_only_policy_accepts_reads_and_rejects_writes() {
        let find = bson::parse_command(r#"{"find":"items"}"#).unwrap();
        assert!(ensure_command_policy(&find, true).is_ok());
        let insert = bson::parse_command(r#"{"insert":"items","documents":[]}"#).unwrap();
        assert_eq!(
            ensure_command_policy(&insert, true),
            Err(Error::PermissionDenied)
        );
        let aggregate =
            bson::parse_command(r#"{"aggregate":"items","pipeline":[{"$out":"other"}]}"#).unwrap();
        assert_eq!(
            ensure_command_policy(&aggregate, true),
            Err(Error::PermissionDenied)
        );
    }

    #[test]
    fn write_errors_are_mapped_to_conflict() {
        let document = vec![
            ("ok".into(), Bson::Int32(1)),
            (
                "writeErrors".into(),
                Bson::Array(vec![Bson::Document(vec![(
                    "code".into(),
                    Bson::Int32(11000),
                )])]),
            ),
        ];
        assert_eq!(check_reply(&document), Err(Error::Conflict));
    }

    #[test]
    fn namespace_not_found_is_the_only_not_found_code() {
        assert_eq!(mongo_error(26), Error::NotFound);
        assert_eq!(mongo_error(7), Error::Unavailable);
        assert_eq!(mongo_error(43), Error::Unavailable);
    }

    #[test]
    fn command_selection_and_metadata_are_stable() {
        let command = bson::parse_command(r#"{"count":"items","query":{}}"#).unwrap();
        assert_eq!(command_name(&command).as_deref(), Some("count"));
        assert_eq!(command_collection(&command), Some("items"));
        assert!(is_metadata("ok"));
        assert!(!is_metadata("n"));
    }
}
