// SPDX-License-Identifier: GPL-3.0-only

//! rqlite adapter over its HTTP API.
//!
//! rqlite exposes SQLite through `/db/query` and `/db/execute`. Each request is
//! one statement; transactions are confined to a single request in the server
//! API, so this adapter does not advertise interactive transactions. A caller
//! cancellation aborts the local HTTP wait, but the server may finish the
//! statement before it observes the closed connection.

use std::sync::{
    Arc,
    atomic::{AtomicBool, Ordering},
};

use base64::{Engine as _, engine::general_purpose::STANDARD};
use reqwest::Method;
use serde_json::{Value as JsonValue, json};
use termera_domain::{CapabilityFuture, Error, Owner, RequestContext};
use termera_security::SecretBytes;
use tokio::{sync::Semaphore, time::timeout_at};

use crate::{
    Column, DatabaseCapabilities, DatabaseConnection, DatabaseEngine, DatabaseProfile,
    DatabaseProvider, MAX_CELL_BYTES, MAX_COLUMNS, Parameters, Query, QueryActivity, QueryControl,
    QueryResult, Row, Value,
    http::{self, HttpClient},
    sql::{self, SqlDialect},
    stream::materialized_rows,
};

const RQLITE_CAPABILITIES: DatabaseCapabilities = DatabaseCapabilities::POSITIONAL_PARAMETERS
    .union(DatabaseCapabilities::STREAMING_RESULTS)
    .union(DatabaseCapabilities::QUERY_CANCELLATION)
    .union(DatabaseCapabilities::READ_ONLY_MODE);

const MAX_RESPONSE_BYTES: usize = 16 * 1024 * 1024;
const MAX_RESULT_ROWS: usize = 100_000;

/// rqlite provider.
#[derive(Default)]
pub struct RqliteProvider;

impl RqliteProvider {
    pub const fn new() -> Self {
        Self
    }

    pub const fn capabilities() -> DatabaseCapabilities {
        RQLITE_CAPABILITIES
    }
}

impl DatabaseProvider for RqliteProvider {
    fn engine(&self) -> DatabaseEngine {
        DatabaseEngine::Rqlite
    }

    fn capabilities(&self) -> DatabaseCapabilities {
        RQLITE_CAPABILITIES
    }

    fn connect<'a>(
        &'a self,
        request: RequestContext<'a>,
        profile: &'a DatabaseProfile,
        credential: Option<&'a SecretBytes>,
    ) -> CapabilityFuture<'a, Box<dyn DatabaseConnection>> {
        Box::pin(async move {
            request.check()?;
            if profile.engine() != DatabaseEngine::Rqlite {
                return Err(Error::Unsupported);
            }
            let (host, port, tls) = match profile.endpoint() {
                crate::DatabaseEndpoint::Network { host, port, tls } => {
                    (host.clone(), port.get(), *tls)
                }
                crate::DatabaseEndpoint::File { .. } => return Err(Error::InvalidInput),
            };
            let secret = match credential {
                Some(secret) => Some(
                    std::str::from_utf8(secret.as_bytes())
                        .map_err(|_| Error::InvalidInput)?
                        .to_owned(),
                ),
                None => None,
            };
            let auth = match (profile.username(), secret.as_deref()) {
                (Some(username), Some(secret)) => Some((username.to_owned(), secret.to_owned())),
                (None, Some(_)) => return Err(Error::InvalidInput),
                (Some(_), None) => return Err(Error::AuthenticationFailed),
                (None, None) => None,
            };
            let client = HttpClient::new(tls, profile.tls_root())?;
            Ok(Box::new(RqliteConnection {
                owner: request.owner(),
                read_only: profile.read_only(),
                host,
                port,
                auth,
                client,
                queries: Arc::new(Semaphore::new(1)),
                closed: AtomicBool::new(false),
            }) as Box<dyn DatabaseConnection>)
        })
    }
}

struct RqliteConnection {
    owner: Owner,
    read_only: bool,
    host: String,
    port: u16,
    auth: Option<(String, String)>,
    client: HttpClient,
    queries: Arc<Semaphore>,
    closed: AtomicBool,
}

impl DatabaseConnection for RqliteConnection {
    fn engine(&self) -> DatabaseEngine {
        DatabaseEngine::Rqlite
    }

    fn capabilities(&self) -> DatabaseCapabilities {
        RQLITE_CAPABILITIES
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
            if self.closed.load(Ordering::Acquire) {
                return Err(Error::Unavailable);
            }
            if control.is_cancelled() {
                return Err(Error::Cancelled);
            }
            let facts = sql::ensure_single_statement(query.sql(), SqlDialect::Sqlite)?;
            if matches!(
                facts.first_keyword.as_str(),
                "BEGIN" | "COMMIT" | "ROLLBACK" | "SAVEPOINT" | "RELEASE"
            ) {
                return Err(Error::Unsupported);
            }
            if self.read_only {
                sql::ensure_read_only(query.sql(), SqlDialect::Sqlite)?;
            }
            let _permit = self
                .queries
                .clone()
                .try_acquire_owned()
                .map_err(|_| Error::ResourceExhausted)?;
            let activity = QueryActivity::new(control.clone(), request.deadline(), Arc::new(|| ()));
            let read = self.read_only || is_query_keyword(&facts.first_keyword);
            let path = if read { "/db/query" } else { "/db/execute" };
            let url = self.client.url(&self.host, self.port, path)?;
            let body = request_body(query.sql(), query.parameters())?;
            let auth = self
                .auth
                .as_ref()
                .map(|(username, secret)| (username.as_str(), secret.as_str()));
            let response = self
                .client
                .request(
                    Method::POST,
                    url,
                    Some(body),
                    "application/json",
                    auth,
                    &activity,
                )
                .await?;
            let status = response.status();
            let bytes = if status.is_success() {
                http::read_body(response, MAX_RESPONSE_BYTES, &activity).await?
            } else {
                http::read_error_body(response, &activity).await?
            };
            if !status.is_success() {
                return Err(response_error(status, &bytes));
            }
            let value: JsonValue =
                serde_json::from_slice(&bytes).map_err(|_| Error::Unavailable)?;
            if let Some(error) = value.get("error").and_then(JsonValue::as_str) {
                return Err(sql_error(error));
            }
            let results = value
                .get("results")
                .and_then(JsonValue::as_array)
                .ok_or(Error::Unavailable)?;
            if results.len() != 1 {
                return Err(Error::Unsupported);
            }
            if read {
                rows_from_result(&results[0], activity)
            } else {
                affected_from_result(&results[0])
            }
        })
    }

    fn close<'a>(&'a self, request: RequestContext<'a>) -> CapabilityFuture<'a, ()> {
        Box::pin(async move {
            request.check()?;
            self.closed.store(true, Ordering::Release);
            let wait = timeout_at(
                request.deadline().into(),
                self.queries.clone().acquire_owned(),
            );
            match wait.await {
                Ok(Ok(permit)) => {
                    drop(permit);
                    request.check()
                }
                Ok(Err(_)) => Err(Error::Internal),
                Err(_) => Err(Error::DeadlineExceeded),
            }
        })
    }
}

fn is_query_keyword(keyword: &str) -> bool {
    matches!(
        keyword,
        "SELECT" | "WITH" | "EXPLAIN" | "VALUES" | "TABLE" | "PRAGMA"
    )
}

fn request_body(sql: &str, parameters: &Parameters) -> Result<String, Error> {
    let statement = match parameters {
        Parameters::None => JsonValue::String(sql.to_owned()),
        Parameters::Positional(values) => {
            let mut statement = Vec::with_capacity(values.len() + 1);
            statement.push(JsonValue::String(sql.to_owned()));
            for value in values {
                statement.push(value_to_json(value)?);
            }
            JsonValue::Array(statement)
        }
        Parameters::Named(_) => return Err(Error::Unsupported),
    };
    serde_json::to_string(&json!([statement])).map_err(|_| Error::Internal)
}

fn value_to_json(value: &Value) -> Result<JsonValue, Error> {
    Ok(match value {
        Value::Null => JsonValue::Null,
        Value::Integer(value) => json!(value),
        Value::Real(value) => {
            let number = serde_json::Number::from_f64(*value).ok_or(Error::InvalidInput)?;
            JsonValue::Number(number)
        }
        Value::Text(value) => JsonValue::String(value.clone()),
        Value::Bool(value) => JsonValue::Bool(*value),
        Value::Bytes(_) => return Err(Error::Unsupported),
    })
}

fn rows_from_result(result: &JsonValue, activity: QueryActivity) -> Result<QueryResult, Error> {
    statement_error(result)?;
    let columns = result
        .get("columns")
        .and_then(JsonValue::as_array)
        .ok_or(Error::Unavailable)?;
    let types = result.get("types").and_then(JsonValue::as_array);
    let values = result
        .get("values")
        .and_then(JsonValue::as_array)
        .ok_or(Error::Unavailable)?;
    if columns.len() > MAX_COLUMNS || values.len() > MAX_RESULT_ROWS {
        return Err(Error::ResourceExhausted);
    }
    let mut metadata = Vec::with_capacity(columns.len());
    for (index, name) in columns.iter().enumerate() {
        let name = name.as_str().ok_or(Error::Unavailable)?;
        let declared = types
            .and_then(|types| types.get(index))
            .and_then(JsonValue::as_str);
        metadata.push(Column::new(name, declared.map(str::to_owned))?);
    }
    let mut rows = Vec::with_capacity(values.len());
    for values in values {
        let values = values.as_array().ok_or(Error::Unavailable)?;
        if values.len() != metadata.len() {
            return Err(Error::Unavailable);
        }
        let mut cells = Vec::with_capacity(values.len());
        for (index, value) in values.iter().enumerate() {
            let declared = types
                .and_then(|types| types.get(index))
                .and_then(JsonValue::as_str);
            cells.push(cell_value(value, declared)?);
        }
        rows.push(Row::new(cells)?);
    }
    materialized_rows(metadata, rows, activity)
}

fn affected_from_result(result: &JsonValue) -> Result<QueryResult, Error> {
    statement_error(result)?;
    // rqlite omits `rows_affected` for some DDL statements. Treat a missing
    // count as zero rather than turning a successful statement into an error.
    let rows_affected = result
        .get("rows_affected")
        .and_then(JsonValue::as_u64)
        .unwrap_or(0);
    let last_insert_id = result.get("last_insert_id").and_then(JsonValue::as_i64);
    Ok(QueryResult::affected(rows_affected, last_insert_id))
}

fn cell_value(value: &JsonValue, declared: Option<&str>) -> Result<Value, Error> {
    if value.is_null() {
        return Ok(Value::Null);
    }
    match declared.map(str::to_ascii_lowercase).as_deref() {
        Some("integer" | "int") => value.as_i64().map(Value::Integer).ok_or(Error::Unsupported),
        Some("real" | "float" | "double") => {
            value.as_f64().map(Value::Real).ok_or(Error::Unsupported)
        }
        Some("text" | "string") => Ok(Value::Text(match value {
            JsonValue::String(text) => text.clone(),
            other => other.to_string(),
        })),
        Some("blob") => {
            let text = value.as_str().ok_or(Error::Unsupported)?;
            let bytes = STANDARD.decode(text).map_err(|_| Error::Unsupported)?;
            if bytes.len() > MAX_CELL_BYTES {
                return Err(Error::ResourceExhausted);
            }
            Ok(Value::Bytes(bytes))
        }
        Some("boolean" | "bool") => match value {
            JsonValue::Bool(value) => Ok(Value::Bool(*value)),
            JsonValue::Number(value) if value.as_u64() == Some(0) => Ok(Value::Bool(false)),
            JsonValue::Number(value) if value.as_u64() == Some(1) => Ok(Value::Bool(true)),
            _ => Err(Error::Unsupported),
        },
        Some("null") => Ok(Value::Null),
        Some("time" | "datetime" | "date") => Ok(Value::Text(match value {
            JsonValue::String(text) => text.clone(),
            other => other.to_string(),
        })),
        _ => infer_value(value),
    }
}

fn infer_value(value: &JsonValue) -> Result<Value, Error> {
    Ok(match value {
        JsonValue::Null => Value::Null,
        JsonValue::Bool(value) => Value::Bool(*value),
        JsonValue::Number(value) => {
            if let Some(integer) = value.as_i64() {
                Value::Integer(integer)
            } else {
                Value::Real(value.as_f64().ok_or(Error::Unsupported)?)
            }
        }
        JsonValue::String(value) => Value::Text(value.clone()),
        JsonValue::Array(_) | JsonValue::Object(_) => Value::Text(value.to_string()),
    })
}

fn statement_error(result: &JsonValue) -> Result<(), Error> {
    match result.get("error").and_then(JsonValue::as_str) {
        Some(error) => Err(sql_error(error)),
        None => Ok(()),
    }
}

fn response_error(status: reqwest::StatusCode, bytes: &[u8]) -> Error {
    let message = serde_json::from_slice::<JsonValue>(bytes)
        .ok()
        .and_then(|value| {
            value
                .get("error")
                .and_then(JsonValue::as_str)
                .map(str::to_owned)
        });
    match message {
        Some(message) => sql_error(&message),
        None => http::status_error(status),
    }
}

fn sql_error(message: &str) -> Error {
    let message = message.to_ascii_lowercase();
    if message.contains("no such table") || message.contains("no such index") {
        Error::NotFound
    } else if message.contains("unique constraint")
        || message.contains("constraint failed")
        || message.contains("database is locked")
    {
        Error::Conflict
    } else if message.contains("not authorized") || message.contains("permission") {
        Error::PermissionDenied
    } else if message.contains("syntax error")
        || message.contains("no such column")
        || message.contains("datatype mismatch")
        || message.contains("invalid")
    {
        Error::InvalidInput
    } else if message.contains("too many") || message.contains("out of memory") {
        Error::ResourceExhausted
    } else {
        Error::InvalidInput
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn provider_reports_rqlite_capabilities() {
        let provider = RqliteProvider::new();
        assert_eq!(provider.engine(), DatabaseEngine::Rqlite);
        let capabilities = provider.capabilities();
        assert!(capabilities.contains(DatabaseCapabilities::POSITIONAL_PARAMETERS));
        assert!(capabilities.contains(DatabaseCapabilities::STREAMING_RESULTS));
        assert!(capabilities.contains(DatabaseCapabilities::QUERY_CANCELLATION));
        assert!(capabilities.contains(DatabaseCapabilities::READ_ONLY_MODE));
        assert!(!capabilities.contains(DatabaseCapabilities::TRANSACTIONS));
        assert!(!capabilities.contains(DatabaseCapabilities::NAMED_PARAMETERS));
    }

    #[test]
    fn request_body_uses_positional_parameters() {
        let parameters = Parameters::positional(vec![
            Value::Integer(7),
            Value::Text("name".into()),
            Value::Bool(true),
        ])
        .unwrap();
        let body = request_body("SELECT ?", &parameters).unwrap();
        assert_eq!(body, r#"[["SELECT ?",7,"name",true]]"#);
        assert_eq!(
            request_body("SELECT 1", &Parameters::None).unwrap(),
            r#"["SELECT 1"]"#
        );
        assert_eq!(
            request_body(
                "SELECT 1",
                &Parameters::named([("value".into(), Value::Integer(1))]).unwrap()
            ),
            Err(Error::Unsupported)
        );
    }

    #[test]
    fn result_types_map_to_bounded_values() {
        assert_eq!(
            cell_value(&json!(1), Some("integer")).unwrap(),
            Value::Integer(1)
        );
        assert_eq!(
            cell_value(&json!(1.5), Some("real")).unwrap(),
            Value::Real(1.5)
        );
        assert_eq!(
            cell_value(&json!("text"), Some("text")).unwrap(),
            Value::Text("text".into())
        );
        assert_eq!(
            cell_value(&json!("AQID"), Some("blob")).unwrap(),
            Value::Bytes(vec![1, 2, 3])
        );
        assert_eq!(
            cell_value(&json!(true), Some("boolean")).unwrap(),
            Value::Bool(true)
        );
        assert_eq!(
            cell_value(&JsonValue::Null, Some("text")).unwrap(),
            Value::Null
        );
    }

    #[test]
    fn ddl_results_without_rows_affected_are_zero() {
        let result = serde_json::json!({});
        let affected = affected_from_result(&result)
            .unwrap()
            .as_affected()
            .expect("affected result");
        assert_eq!(affected.rows_affected(), 0);
    }

    #[test]
    fn http_success_with_statement_error_is_not_a_success() {
        let body = json!({"results": [{"error": "no such table: missing"}]});
        let activity = QueryActivity::new(
            QueryControl::new(),
            std::time::Instant::now() + std::time::Duration::from_secs(5),
            Arc::new(|| ()),
        );
        let result = body.pointer("/results/0").expect("statement result");
        assert_eq!(
            rows_from_result(result, activity).unwrap_err(),
            Error::NotFound
        );

        let body = json!({"results": [{"error": "UNIQUE constraint failed: items.id"}]});
        let result = body.pointer("/results/0").expect("statement result");
        assert_eq!(affected_from_result(result).unwrap_err(), Error::Conflict);
    }

    #[test]
    fn sql_errors_map_without_exposing_remote_text() {
        assert_eq!(sql_error("no such table: missing"), Error::NotFound);
        assert_eq!(
            sql_error("UNIQUE constraint failed: items.id"),
            Error::Conflict
        );
        assert_eq!(sql_error("syntax error near FROM"), Error::InvalidInput);
        assert_eq!(sql_error("not authorized"), Error::PermissionDenied);
    }
}
