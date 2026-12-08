// SPDX-License-Identifier: GPL-3.0-only

//! Redis adapter over RESP.
//!
//! A query is one Redis command line, for example `SET key value` or
//! `HGETALL key`. Quoting and backslash escapes are accepted. The adapter does
//! not accept SQL parameters for Redis; values are part of the command text.
//! A read-only profile uses a command allowlist. There is no server-side query
//! cancellation, so a cancelled command closes the socket and the adapter
//! reconnects for the next call.

use std::{
    collections::BTreeSet,
    fmt,
    sync::{
        Arc, Mutex,
        atomic::{AtomicBool, Ordering},
    },
    time::Instant,
};

use termera_domain::{CapabilityFuture, Error, Owner, RequestContext};
use termera_security::SecretBytes;
use tokio::{
    runtime::Handle,
    sync::{OwnedSemaphorePermit, Semaphore},
    time::timeout_at,
};

use crate::{
    Column, DatabaseCapabilities, DatabaseConnection, DatabaseEngine, DatabaseProfile,
    DatabaseProvider, MAX_CELL_BYTES, MAX_COLUMNS, MAX_PARAMETERS, Parameters, Query,
    QueryActivity, QueryControl, QueryResult, Row, Value, net::Socket, stream::materialized_rows,
};

const REDIS_CAPABILITIES: DatabaseCapabilities = DatabaseCapabilities::STREAMING_RESULTS
    .union(DatabaseCapabilities::QUERY_CANCELLATION)
    .union(DatabaseCapabilities::READ_ONLY_MODE);

const MAX_REPLY_BYTES: usize = 16 * 1024 * 1024;
const MAX_RESULT_ROWS: usize = 100_000;
const MAX_NESTING: usize = 8;

/// Redis provider.
pub struct RedisProvider {
    runtime: Handle,
}

impl RedisProvider {
    pub fn new(runtime: Handle) -> Self {
        Self { runtime }
    }

    pub const fn capabilities() -> DatabaseCapabilities {
        REDIS_CAPABILITIES
    }
}

impl DatabaseProvider for RedisProvider {
    fn engine(&self) -> DatabaseEngine {
        DatabaseEngine::Redis
    }

    fn capabilities(&self) -> DatabaseCapabilities {
        REDIS_CAPABILITIES
    }

    fn connect<'a>(
        &'a self,
        request: RequestContext<'a>,
        profile: &'a DatabaseProfile,
        credential: Option<&'a SecretBytes>,
    ) -> CapabilityFuture<'a, Box<dyn DatabaseConnection>> {
        Box::pin(async move {
            request.check()?;
            if profile.engine() != DatabaseEngine::Redis {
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
            let database = profile
                .database()
                .parse::<u32>()
                .map_err(|_| Error::InvalidInput)?;
            let secret = match credential {
                Some(secret) => Some(
                    std::str::from_utf8(secret.as_bytes())
                        .map_err(|_| Error::InvalidInput)?
                        .to_owned(),
                ),
                None => None,
            };
            let username = profile.username().map(str::to_owned);
            if username.is_some() && secret.is_none() {
                return Err(Error::AuthenticationFailed);
            }
            let config = RedisConfig {
                host,
                port,
                tls,
                tls_root: profile.tls_root().map(std::path::Path::to_owned),
                database,
                username,
                secret,
            };
            let deadline = request.deadline();
            let owner = request.owner();
            let connect_config = config.clone();
            let job = self
                .runtime
                .spawn_blocking(move || open_connection(&connect_config, deadline));
            let wait = {
                let _entered = self.runtime.enter();
                timeout_at(deadline.into(), job)
            };
            let connection = wait
                .await
                .map_err(|_| Error::DeadlineExceeded)?
                .map_err(|_| Error::Internal)??;
            request.check()?;
            Ok(Box::new(RedisConnection {
                owner,
                state: Arc::new(RedisState::new(config, profile.read_only(), connection)),
            }) as Box<dyn DatabaseConnection>)
        })
    }
}

#[derive(Clone)]
struct RedisConfig {
    host: String,
    port: u16,
    tls: crate::DatabaseTls,
    tls_root: Option<std::path::PathBuf>,
    database: u32,
    username: Option<String>,
    secret: Option<String>,
}

impl fmt::Debug for RedisConfig {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter
            .debug_struct("RedisConfig")
            .field("host", &self.host)
            .field("port", &self.port)
            .field("tls", &self.tls)
            .field("database", &self.database)
            .field("username", &self.username)
            .finish_non_exhaustive()
    }
}

struct RedisState {
    config: RedisConfig,
    read_only: bool,
    connection: Mutex<Option<RedisWire>>,
    current: Mutex<Option<QueryActivity>>,
    queries: Arc<Semaphore>,
    closed: AtomicBool,
}

impl RedisState {
    fn new(config: RedisConfig, read_only: bool, connection: RedisWire) -> Self {
        Self {
            config,
            read_only,
            connection: Mutex::new(Some(connection)),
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

struct RedisConnection {
    owner: Owner,
    state: Arc<RedisState>,
}

impl DatabaseConnection for RedisConnection {
    fn engine(&self) -> DatabaseEngine {
        DatabaseEngine::Redis
    }

    fn capabilities(&self) -> DatabaseCapabilities {
        REDIS_CAPABILITIES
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
            let command = parse_command(query.sql())?;
            ensure_command_policy(&command, self.state.read_only)?;
            let _permit = self.state.acquire()?;
            let activity = QueryActivity::new(control.clone(), request.deadline(), Arc::new(|| ()));
            self.state.begin(activity.clone())?;
            let state = self.state.clone();
            let worker_activity = activity.clone();
            let job = Handle::current().spawn_blocking(move || {
                let result = run_command(&state, &command, &worker_activity);
                state.finish();
                result
            });
            let wait = timeout_at(request.deadline().into(), job);
            let result = match wait.await {
                Ok(Ok(result)) => result,
                Ok(Err(_)) => Err(Error::Internal),
                Err(_) => {
                    activity.abandon();
                    Err(Error::DeadlineExceeded)
                }
            };
            let (columns, rows) = result?;
            materialized_rows(columns, rows, activity)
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
                    let connection = {
                        let mut connection = self
                            .state
                            .connection
                            .try_lock()
                            .map_err(|_| Error::ResourceExhausted)?;
                        connection.take()
                    };
                    drop(permit);
                    if let Some(connection) = connection {
                        connection.socket.shutdown();
                    }
                    request.check()
                }
                Ok(Err(_)) => Err(Error::Internal),
                Err(_) => Err(Error::DeadlineExceeded),
            }
        })
    }
}

type Prepared = (Vec<Column>, Vec<Row>);

fn open_connection(config: &RedisConfig, deadline: Instant) -> Result<RedisWire, Error> {
    let activity = QueryActivity::new(QueryControl::new(), deadline, Arc::new(|| ()));
    let socket = Socket::connect(
        &config.host,
        config.port,
        config.tls,
        config.tls_root.as_deref(),
        deadline,
    )?;
    let mut connection = RedisWire {
        socket,
        read_bytes: 0,
    };
    if let Some(secret) = &config.secret {
        let args = match &config.username {
            Some(username) => vec!["AUTH".to_owned(), username.clone(), secret.clone()],
            None => vec!["AUTH".to_owned(), secret.clone()],
        };
        let reply = connection.send(&args, &activity)?;
        check_status(reply)?;
    }
    let reply = connection.send(
        &["SELECT".to_owned(), config.database.to_string()],
        &activity,
    )?;
    check_status(reply)?;
    Ok(connection)
}

fn check_status(reply: Reply) -> Result<(), Error> {
    match reply {
        Reply::Error(message) => Err(command_error(&message)),
        Reply::Simple(_) => Ok(()),
        _ => Err(Error::Unavailable),
    }
}

fn run_command(
    state: &RedisState,
    command: &[String],
    activity: &QueryActivity,
) -> Result<Prepared, Error> {
    let mut connection = state
        .connection
        .try_lock()
        .map_err(|_| Error::ResourceExhausted)?;
    if connection.is_none() {
        let opened = open_wire(&state.config, activity)?;
        *connection = Some(opened);
    }
    let wire = connection.as_mut().ok_or(Error::Internal)?;
    let reply = match wire.send(command, activity) {
        Ok(reply) => reply,
        Err(error) => {
            let _ = connection.take();
            return Err(error);
        }
    };
    match reply {
        Reply::Error(message) => Err(command_error(&message)),
        reply => tabulate(command, reply, activity),
    }
}

fn open_wire(config: &RedisConfig, activity: &QueryActivity) -> Result<RedisWire, Error> {
    let socket = Socket::connect(
        &config.host,
        config.port,
        config.tls,
        config.tls_root.as_deref(),
        activity.deadline(),
    )?;
    let mut wire = RedisWire {
        socket,
        read_bytes: 0,
    };
    if let Some(secret) = &config.secret {
        let args = match &config.username {
            Some(username) => vec!["AUTH".to_owned(), username.clone(), secret.clone()],
            None => vec!["AUTH".to_owned(), secret.clone()],
        };
        check_status(wire.send(&args, activity)?)?;
    }
    check_status(wire.send(
        &["SELECT".to_owned(), config.database.to_string()],
        activity,
    )?)?;
    Ok(wire)
}

struct RedisWire {
    socket: Socket,
    read_bytes: usize,
}

impl RedisWire {
    fn send(&mut self, args: &[String], activity: &QueryActivity) -> Result<Reply, Error> {
        self.read_bytes = 0;
        let mut request = Vec::new();
        request.extend_from_slice(format!("*{}\r\n", args.len()).as_bytes());
        for arg in args {
            if arg.len() > MAX_CELL_BYTES {
                return Err(Error::ResourceExhausted);
            }
            request.extend_from_slice(format!("${}\r\n", arg.len()).as_bytes());
            request.extend_from_slice(arg.as_bytes());
            request.extend_from_slice(b"\r\n");
        }
        self.socket.write_all(&request)?;
        self.read_reply(activity, 0)
    }

    fn read_reply(&mut self, activity: &QueryActivity, depth: usize) -> Result<Reply, Error> {
        if depth > MAX_NESTING {
            return Err(Error::Unsupported);
        }
        let prefix = self.socket.read_byte(activity)?;
        match prefix {
            b'+' => Ok(Reply::Simple(self.read_line(activity)?)),
            b'-' => Ok(Reply::Error(self.read_line(activity)?)),
            b':' => Ok(Reply::Integer(
                self.read_line(activity)?
                    .parse()
                    .map_err(|_| Error::Unavailable)?,
            )),
            b'$' => {
                let length: i64 = self
                    .read_line(activity)?
                    .parse()
                    .map_err(|_| Error::Unavailable)?;
                if length == -1 {
                    return Ok(Reply::Bulk(None));
                }
                let length = usize::try_from(length).map_err(|_| Error::Unavailable)?;
                if length > MAX_CELL_BYTES {
                    return Err(Error::ResourceExhausted);
                }
                self.charge(length + 2)?;
                let mut bytes = vec![0_u8; length];
                self.socket.read_exact(&mut bytes, activity)?;
                let mut end = [0_u8; 2];
                self.socket.read_exact(&mut end, activity)?;
                if end != *b"\r\n" {
                    return Err(Error::Unavailable);
                }
                Ok(Reply::Bulk(Some(bytes)))
            }
            b'*' => {
                let count: i64 = self
                    .read_line(activity)?
                    .parse()
                    .map_err(|_| Error::Unavailable)?;
                if count == -1 {
                    return Ok(Reply::Array(None));
                }
                let count = usize::try_from(count).map_err(|_| Error::Unavailable)?;
                if count > MAX_RESULT_ROWS {
                    return Err(Error::ResourceExhausted);
                }
                let mut items = Vec::with_capacity(count);
                for _ in 0..count {
                    items.push(self.read_reply(activity, depth + 1)?);
                }
                Ok(Reply::Array(Some(items)))
            }
            _ => Err(Error::Unsupported),
        }
    }

    fn read_line(&mut self, activity: &QueryActivity) -> Result<String, Error> {
        let mut bytes = Vec::new();
        loop {
            let byte = self.socket.read_byte(activity)?;
            self.charge(1)?;
            if byte == b'\r' {
                let next = self.socket.read_byte(activity)?;
                self.charge(1)?;
                if next != b'\n' {
                    return Err(Error::Unavailable);
                }
                return String::from_utf8(bytes).map_err(|_| Error::Unsupported);
            }
            if bytes.len() >= 64 * 1024 {
                return Err(Error::ResourceExhausted);
            }
            bytes.push(byte);
        }
    }

    fn charge(&mut self, bytes: usize) -> Result<(), Error> {
        self.read_bytes = self.read_bytes.saturating_add(bytes);
        if self.read_bytes > MAX_REPLY_BYTES {
            Err(Error::ResourceExhausted)
        } else {
            Ok(())
        }
    }
}

enum Reply {
    Simple(String),
    Error(String),
    Integer(i64),
    Bulk(Option<Vec<u8>>),
    Array(Option<Vec<Reply>>),
}

fn tabulate(command: &[String], reply: Reply, activity: &QueryActivity) -> Result<Prepared, Error> {
    let name = command
        .first()
        .map_or_else(String::new, |value| value.to_ascii_uppercase());
    match reply {
        Reply::Array(Some(items)) => {
            if items.is_empty() {
                return Ok((vec![Column::new("value", None)?], Vec::new()));
            }
            if name == "SCAN" && items.len() == 2 {
                let cursor = scalar_value(&items[0])?;
                let Reply::Array(Some(keys)) = &items[1] else {
                    return Err(Error::Internal);
                };
                let columns = vec![
                    Column::new("cursor", None)?,
                    Column::new("key", None)?,
                ];
                if keys.is_empty() {
                    return Ok((columns, vec![Row::new(vec![cursor, Value::Null])?]));
                }
                let rows = keys
                    .iter()
                    .map(|key| Row::new(vec![cursor.clone(), scalar_value(key)?]))
                    .collect::<Result<Vec<_>, _>>()?;
                return Ok((columns, rows));
            }
            if items.iter().all(is_scalar) {
                if name == "HGETALL" && items.len() % 2 == 0 {
                    let mut rows = Vec::with_capacity(items.len() / 2);
                    for pair in items.chunks_exact(2) {
                        rows.push(Row::new(vec![
                            scalar_value(&pair[0])?,
                            scalar_value(&pair[1])?,
                        ])?);
                    }
                    return Ok((
                        vec![Column::new("field", None)?, Column::new("value", None)?],
                        rows,
                    ));
                }
                if name == "ZRANGE"
                    && command
                        .iter()
                        .any(|arg| arg.eq_ignore_ascii_case("WITHSCORES"))
                    && items.len() % 2 == 0
                {
                    let mut rows = Vec::with_capacity(items.len() / 2);
                    for pair in items.chunks_exact(2) {
                        rows.push(Row::new(vec![
                            scalar_value(&pair[0])?,
                            scalar_value(&pair[1])?,
                        ])?);
                    }
                    return Ok((
                        vec![Column::new("member", None)?, Column::new("score", None)?],
                        rows,
                    ));
                }
                let rows = items
                    .iter()
                    .map(|item| Row::new(vec![scalar_value(item)?]))
                    .collect::<Result<Vec<_>, _>>()?;
                return Ok((vec![Column::new("value", None)?], rows));
            }
            if items
                .iter()
                .all(|item| matches!(item, Reply::Array(Some(_))))
            {
                let width = items
                    .iter()
                    .map(|item| match item {
                        Reply::Array(Some(values)) => values.len(),
                        _ => 0,
                    })
                    .max()
                    .unwrap_or(0);
                if width > MAX_COLUMNS {
                    return Err(Error::ResourceExhausted);
                }
                let columns = (0..width)
                    .map(|index| Column::new(format!("value.{index}"), None))
                    .collect::<Result<Vec<_>, _>>()?;
                let rows = items
                    .iter()
                    .map(|item| {
                        let values: &[Reply] = match item {
                            Reply::Array(Some(values)) => values.as_slice(),
                            _ => &[],
                        };
                        let mut cells = Vec::with_capacity(width);
                        for index in 0..width {
                            cells.push(
                                values
                                    .get(index)
                                    .map(scalar_value)
                                    .transpose()?
                                    .unwrap_or(Value::Null),
                            );
                        }
                        Row::new(cells)
                    })
                    .collect::<Result<Vec<_>, _>>()?;
                return Ok((columns, rows));
            }
            let rows = items
                .iter()
                .map(|item| Row::new(vec![Value::Text(render_reply(item))]))
                .collect::<Result<Vec<_>, _>>()?;
            Ok((vec![Column::new("value", None)?], rows))
        }
        reply => {
            activity.check()?;
            Ok((
                vec![Column::new("value", None)?],
                vec![Row::new(vec![scalar_value(&reply)?])?],
            ))
        }
    }
}

fn is_scalar(reply: &Reply) -> bool {
    !matches!(reply, Reply::Array(_))
}

fn scalar_value(reply: &Reply) -> Result<Value, Error> {
    Ok(match reply {
        Reply::Simple(value) => Value::Text(value.clone()),
        Reply::Integer(value) => Value::Integer(*value),
        Reply::Bulk(Some(value)) => match std::str::from_utf8(value) {
            Ok(text) => Value::Text(text.to_owned()),
            Err(_) => Value::Bytes(value.clone()),
        },
        Reply::Bulk(None) => Value::Null,
        Reply::Array(_) => Value::Text(render_reply(reply)),
        Reply::Error(_) => return Err(Error::Internal),
    })
}

impl fmt::Debug for Reply {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Simple(value) => write!(formatter, "Simple({} bytes)", value.len()),
            Self::Error(_) => formatter.write_str("Error(..)"),
            Self::Integer(value) => write!(formatter, "Integer({value})"),
            Self::Bulk(Some(value)) => write!(formatter, "Bulk({} bytes)", value.len()),
            Self::Bulk(None) => formatter.write_str("Bulk(null)"),
            Self::Array(Some(values)) => write!(formatter, "Array({} values)", values.len()),
            Self::Array(None) => formatter.write_str("Array(null)"),
        }
    }
}

fn render_reply(reply: &Reply) -> String {
    match reply {
        Reply::Simple(value) => value.clone(),
        Reply::Error(_) => "error".to_owned(),
        Reply::Integer(value) => value.to_string(),
        Reply::Bulk(Some(value)) => String::from_utf8_lossy(value).into_owned(),
        Reply::Bulk(None) => "null".to_owned(),
        Reply::Array(Some(items)) => {
            let values = items.iter().map(render_reply).collect::<Vec<_>>();
            format!("[{}]", values.join(","))
        }
        Reply::Array(None) => "null".to_owned(),
    }
}

fn parse_command(sql: &str) -> Result<Vec<String>, Error> {
    let mut arguments = Vec::new();
    let mut current = String::new();
    let mut has_current = false;
    let mut escaped = false;
    let mut single = false;
    let mut double = false;
    for character in sql.chars() {
        if escaped {
            current.push(match character {
                'n' => '\n',
                'r' => '\r',
                't' => '\t',
                other => other,
            });
            escaped = false;
            has_current = true;
            continue;
        }
        if single {
            if character == '\'' {
                single = false;
            } else {
                current.push(character);
            }
            has_current = true;
            continue;
        }
        if double {
            if character == '\\' {
                escaped = true;
            } else if character == '"' {
                double = false;
            } else {
                current.push(character);
            }
            has_current = true;
            continue;
        }
        match character {
            '\\' => {
                escaped = true;
                has_current = true;
            }
            '\'' => {
                single = true;
                has_current = true;
            }
            '"' => {
                double = true;
                has_current = true;
            }
            value if value.is_whitespace() => {
                if has_current {
                    arguments.push(std::mem::take(&mut current));
                    has_current = false;
                }
            }
            value => {
                current.push(value);
                has_current = true;
            }
        }
    }
    if escaped || single || double {
        return Err(Error::InvalidInput);
    }
    if has_current {
        arguments.push(current);
    }
    if arguments.is_empty() {
        return Err(Error::InvalidInput);
    }
    if arguments.len() > MAX_PARAMETERS {
        return Err(Error::ResourceExhausted);
    }
    if arguments
        .iter()
        .any(|argument| argument.len() > MAX_CELL_BYTES)
    {
        return Err(Error::ResourceExhausted);
    }
    Ok(arguments)
}

fn ensure_command_policy(command: &[String], read_only: bool) -> Result<(), Error> {
    let name = command
        .first()
        .map(|value| value.to_ascii_uppercase())
        .ok_or(Error::InvalidInput)?;
    let read_commands: BTreeSet<&str> = [
        "BITCOUNT",
        "BITPOS",
        "DBSIZE",
        "ECHO",
        "EXISTS",
        "EXPIRETIME",
        "GEODIST",
        "GEOHASH",
        "GEOPOS",
        "GET",
        "GETBIT",
        "GETRANGE",
        "HGET",
        "HGETALL",
        "HEXISTS",
        "HKEYS",
        "HLEN",
        "HMGET",
        "HSCAN",
        "HSTRLEN",
        "HVALS",
        "KEYS",
        "LINDEX",
        "LLEN",
        "LPOS",
        "LRANGE",
        "MEMORY",
        "MGET",
        "OBJECT",
        "PING",
        "PTTL",
        "SCAN",
        "SCARD",
        "SDIFF",
        "SINTER",
        "SISMEMBER",
        "SMEMBERS",
        "SMISMEMBER",
        "SRANDMEMBER",
        "SSCAN",
        "STRLEN",
        "SUNION",
        "TIME",
        "TTL",
        "TYPE",
        "XINFO",
        "XLEN",
        "XPENDING",
        "XRANGE",
        "XREVRANGE",
        "ZCARD",
        "ZCOUNT",
        "ZLEXCOUNT",
        "ZRANGE",
        "ZRANGEBYLEX",
        "ZRANGEBYSCORE",
        "ZRANK",
        "ZREVRANGE",
        "ZREVRANGEBYLEX",
        "ZREVRANGEBYSCORE",
        "ZREVRANK",
        "ZSCAN",
        "ZSCORE",
    ]
    .into_iter()
    .collect();
    let forbidden: BTreeSet<&str> = [
        "ACL",
        "AUTH",
        "BGREWRITEAOF",
        "BGSAVE",
        "CLIENT",
        "CLUSTER",
        "CONFIG",
        "DEBUG",
        "FAILOVER",
        "FLUSHALL",
        "FLUSHDB",
        "HELLO",
        "MODULE",
        "MONITOR",
        "MOVE",
        "MIGRATE",
        "REPLICAOF",
        "RESET",
        "SAVE",
        "SHUTDOWN",
        "SLAVEOF",
        "SWAPDB",
    ]
    .into_iter()
    .collect();
    if read_only && !read_commands.contains(name.as_str()) {
        return Err(Error::PermissionDenied);
    }
    if !read_only && forbidden.contains(name.as_str()) {
        return Err(Error::PermissionDenied);
    }
    Ok(())
}

fn command_error(message: &str) -> Error {
    let message = message.to_ascii_uppercase();
    if message.starts_with("NOAUTH")
        || message.starts_with("WRONGPASS")
        || message.contains("INVALID password")
    {
        Error::AuthenticationFailed
    } else if message.starts_with("NOPERM") || message.starts_with("READONLY") {
        Error::PermissionDenied
    } else if message.starts_with("MOVED")
        || message.starts_with("ASK")
        || message.starts_with("CLUSTERDOWN")
        || message.starts_with("LOADING")
        || message.starts_with("MASTERDOWN")
        || message.starts_with("BUSY")
    {
        Error::Unavailable
    } else if message.starts_with("OOM") {
        Error::ResourceExhausted
    } else if message.starts_with("WRONGTYPE")
        || message.starts_with("ERR")
        || message.starts_with("EXECABORT")
    {
        Error::InvalidInput
    } else {
        Error::Internal
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn provider_reports_redis_capabilities() {
        let runtime = tokio::runtime::Builder::new_current_thread()
            .build()
            .unwrap();
        let provider = RedisProvider::new(runtime.handle().clone());
        assert_eq!(provider.engine(), DatabaseEngine::Redis);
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

    fn command(parts: &[&str]) -> Vec<String> {
        parts.iter().map(|part| (*part).to_owned()).collect()
    }

    #[test]
    fn command_parser_handles_quotes_and_escapes() {
        assert_eq!(
            parse_command(r#"SET key "hello world""#).unwrap(),
            command(&["SET", "key", "hello world"])
        );
        assert_eq!(
            parse_command("SET key 'it''s'").unwrap(),
            command(&["SET", "key", "its"])
        );
        assert_eq!(
            parse_command(r#"SET key back\ slash"#).unwrap(),
            command(&["SET", "key", "back slash"])
        );
        assert_eq!(
            parse_command("SET key \"\"").unwrap(),
            command(&["SET", "key", ""])
        );
        assert!(parse_command("SET key \"unterminated").is_err());
        assert!(parse_command("   ").is_err());
    }

    #[test]
    fn read_only_policy_allows_reads_and_rejects_writes() {
        assert!(ensure_command_policy(&["GET".into(), "key".into()], true).is_ok());
        assert_eq!(
            ensure_command_policy(&["SET".into(), "key".into(), "value".into()], true),
            Err(Error::PermissionDenied)
        );
        assert!(
            ensure_command_policy(&["SET".into(), "key".into(), "value".into()], false).is_ok()
        );
        assert_eq!(
            ensure_command_policy(&["FLUSHALL".into()], false),
            Err(Error::PermissionDenied)
        );
    }

    #[test]
    fn scan_is_presented_as_cursor_and_keys() {
        let command = vec!["SCAN".to_owned(), "0".to_owned()];
        let reply = Reply::Array(Some(vec![
            Reply::Bulk(Some(b"7".to_vec())),
            Reply::Array(Some(vec![
                Reply::Bulk(Some(b"alpha".to_vec())),
                Reply::Bulk(Some(b"beta".to_vec())),
            ])),
        ]));
        let activity = QueryActivity::new(
            QueryControl::new(),
            Instant::now() + std::time::Duration::from_secs(5),
            Arc::new(|| ()),
        );
        let (columns, rows) = tabulate(&command, reply, &activity).unwrap();
        assert_eq!(columns[0].name(), "cursor");
        assert_eq!(columns[1].name(), "key");
        assert_eq!(rows[0].get(0), Some(&Value::Text("7".into())));
        assert_eq!(rows[0].get(1), Some(&Value::Text("alpha".into())));
        assert_eq!(rows[1].get(1), Some(&Value::Text("beta".into())));

        let reply = Reply::Array(Some(vec![
            Reply::Bulk(Some(b"0".to_vec())),
            Reply::Array(Some(Vec::new())),
        ]));
        let (columns, rows) = tabulate(&command, reply, &activity).unwrap();
        assert_eq!(columns[0].name(), "cursor");
        assert_eq!(rows[0].get(0), Some(&Value::Text("0".into())));
        assert_eq!(rows[0].get(1), Some(&Value::Null));
    }

    #[test]
    fn hgetall_is_presented_as_field_value_pairs() {
        let command = vec!["HGETALL".to_owned(), "hash".to_owned()];
        let reply = Reply::Array(Some(vec![
            Reply::Bulk(Some(b"field".to_vec())),
            Reply::Bulk(Some(b"value".to_vec())),
        ]));
        let activity = QueryActivity::new(
            QueryControl::new(),
            Instant::now() + std::time::Duration::from_secs(5),
            Arc::new(|| ()),
        );
        let (columns, rows) = tabulate(&command, reply, &activity).unwrap();
        assert_eq!(columns[0].name(), "field");
        assert_eq!(rows[0].get(1), Some(&Value::Text("value".into())));
    }
}
