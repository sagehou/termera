// SPDX-License-Identifier: GPL-3.0-only

//! Elasticsearch adapter over the HTTP API.
//!
//! A query is either a JSON request body, which is sent to
//! `POST /<database>/_search`, or a request line followed by an optional body:
//!
//! ```text
//! PUT /termera-items
//! {"settings":{"number_of_shards":1}}
//! ```
//!
//! The adapter returns hits as `_index`, `_id`, `_score` and `_source`. A
//! read-only profile allows safe reads and rejects writes by method and path.

use std::sync::{
    Arc,
    atomic::{AtomicBool, Ordering},
};

use reqwest::{
    Method, StatusCode,
    header::CONTENT_TYPE,
};
use serde_json::Value as JsonValue;
use termera_domain::{CapabilityFuture, Error, Owner, RequestContext};
use termera_security::SecretBytes;
use tokio::{
    sync::Semaphore,
    time::timeout_at,
};

use crate::{
    Column, DatabaseCapabilities, DatabaseConnection, DatabaseEngine, DatabaseProfile,
    DatabaseProvider, MAX_COLUMNS, Parameters, Query, QueryActivity, QueryControl, QueryResult, Row,
    Value,
    http::{self, HttpClient},
    stream::materialized_rows,
};

const ELASTICSEARCH_CAPABILITIES: DatabaseCapabilities = DatabaseCapabilities::STREAMING_RESULTS
    .union(DatabaseCapabilities::QUERY_CANCELLATION)
    .union(DatabaseCapabilities::READ_ONLY_MODE);

const MAX_RESPONSE_BYTES: usize = 16 * 1024 * 1024;
const MAX_RESULT_ROWS: usize = 100_000;

/// Elasticsearch provider.
#[derive(Default)]
pub struct ElasticsearchProvider;

impl ElasticsearchProvider {
    pub const fn new() -> Self {
        Self
    }

    pub const fn capabilities() -> DatabaseCapabilities {
        ELASTICSEARCH_CAPABILITIES
    }
}

impl DatabaseProvider for ElasticsearchProvider {
    fn engine(&self) -> DatabaseEngine {
        DatabaseEngine::Elasticsearch
    }

    fn capabilities(&self) -> DatabaseCapabilities {
        ELASTICSEARCH_CAPABILITIES
    }

    fn connect<'a>(
        &'a self,
        request: RequestContext<'a>,
        profile: &'a DatabaseProfile,
        credential: Option<&'a SecretBytes>,
    ) -> CapabilityFuture<'a, Box<dyn DatabaseConnection>> {
        Box::pin(async move {
            request.check()?;
            if profile.engine() != DatabaseEngine::Elasticsearch {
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
            let auth = match (profile.username(), secret) {
                (Some(username), Some(secret)) => Some((username.to_owned(), secret)),
                (Some(username), None) => Some((username.to_owned(), String::new())),
                (None, Some(_)) => return Err(Error::InvalidInput),
                (None, None) => None,
            };
            let client = HttpClient::new(tls, profile.tls_root())?;
            Ok(Box::new(ElasticsearchConnection {
                owner: request.owner(),
                read_only: profile.read_only(),
                database: profile.database().to_owned(),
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

struct ElasticsearchConnection {
    owner: Owner,
    read_only: bool,
    database: String,
    host: String,
    port: u16,
    auth: Option<(String, String)>,
    client: HttpClient,
    queries: Arc<Semaphore>,
    closed: AtomicBool,
}

impl DatabaseConnection for ElasticsearchConnection {
    fn engine(&self) -> DatabaseEngine {
        DatabaseEngine::Elasticsearch
    }

    fn capabilities(&self) -> DatabaseCapabilities {
        ELASTICSEARCH_CAPABILITIES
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
            if !matches!(query.parameters(), Parameters::None) {
                return Err(Error::Unsupported);
            }
            let spec = parse_query(query.sql(), &self.database)?;
            if self.read_only {
                ensure_read_only(spec.method(), spec.path())?;
            }
            let _permit = self
                .queries
                .clone()
                .try_acquire_owned()
                .map_err(|_| Error::ResourceExhausted)?;
            let activity = QueryActivity::new(control.clone(), request.deadline(), Arc::new(|| ()));
            let url = self.client.url(&self.host, self.port, spec.path())?;
            let auth = self
                .auth
                .as_ref()
                .map(|(username, secret)| (username.as_str(), secret.as_str()));
            let content_type = if spec.path().contains("_bulk") {
                "application/x-ndjson"
            } else {
                "application/json"
            };
            let response = self
                .client
                .request(
                    spec.method().clone(),
                    url,
                    spec.body().map(str::to_owned),
                    content_type,
                    auth,
                    &activity,
                )
                .await?;
            let status = response.status();
            let content_type = response
                .headers()
                .get(CONTENT_TYPE)
                .and_then(|value| value.to_str().ok())
                .unwrap_or("")
                .to_ascii_lowercase();
            let bytes = if status.is_success() {
                http::read_body(response, MAX_RESPONSE_BYTES, &activity).await?
            } else {
                http::read_error_body(response, &activity).await?
            };
            if !status.is_success() {
                return Err(response_error(status, &bytes));
            }
            if bytes.is_empty() || status == StatusCode::NO_CONTENT {
                return Ok(QueryResult::affected(0, None));
            }
            if content_type.contains("json") {
                let value: JsonValue =
                    serde_json::from_slice(&bytes).map_err(|_| Error::Unavailable)?;
                if let Some(error) = value.get("error") {
                    return Err(json_error(status, error));
                }
                json_result(value, activity)
            } else {
                text_result(&bytes, activity)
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

struct RequestSpec {
    method: Method,
    path: String,
    body: Option<String>,
}

impl RequestSpec {
    fn method(&self) -> &Method {
        &self.method
    }

    fn path(&self) -> &str {
        &self.path
    }

    fn body(&self) -> Option<&str> {
        self.body.as_deref()
    }
}

fn parse_query(sql: &str, database: &str) -> Result<RequestSpec, Error> {
    let sql = sql.trim();
    if sql.starts_with('{') || sql.starts_with('[') {
        return Ok(RequestSpec {
            method: Method::POST,
            path: format!("/{}/_search", path_segment(database)),
            body: Some(sql.to_owned()),
        });
    }
    let (head, rest) = sql.split_once('\n').unwrap_or((sql, ""));
    let mut parts = head.split_whitespace();
    let method = parts.next().ok_or(Error::InvalidInput)?;
    let path = parts.next().ok_or(Error::InvalidInput)?;
    if parts.next().is_some() {
        return Err(Error::InvalidInput);
    }
    let method = Method::from_bytes(method.as_bytes()).map_err(|_| Error::InvalidInput)?;
    if !matches!(
        method.as_str(),
        "GET" | "POST" | "PUT" | "DELETE" | "HEAD" | "PATCH"
    ) {
        return Err(Error::Unsupported);
    }
    if !path.starts_with('/')
        || path.contains('\0')
        || path.chars().any(char::is_control)
        || path.len() > 1024 * 1024
    {
        return Err(Error::InvalidInput);
    }
    let body = rest.strip_prefix('\n').unwrap_or(rest);
    Ok(RequestSpec {
        method,
        path: path.to_owned(),
        body: if body.trim().is_empty() {
            None
        } else {
            Some(body.to_owned())
        },
    })
}

fn path_segment(text: &str) -> String {
    let mut encoded = String::new();
    for byte in text.bytes() {
        if byte.is_ascii_alphanumeric() || matches!(byte, b'-' | b'_' | b'.' | b'~') {
            encoded.push(char::from(byte));
        } else {
            encoded.push('%');
            encoded.push_str(&format!("{byte:02X}"));
        }
    }
    encoded
}

fn ensure_read_only(method: &Method, path: &str) -> Result<(), Error> {
    if method == &Method::GET || method == &Method::HEAD {
        return Ok(());
    }
    if has_write_segment(path) {
        return Err(Error::PermissionDenied);
    }
    if method == &Method::POST {
        let allowed = [
            "_search",
            "_count",
            "_msearch",
            "_field_caps",
            "_validate/query",
            "_explain",
            "_terms_enum",
            "_sql",
            "_render/template",
            "_search/template",
        ];
        if allowed.iter().any(|segment| path.contains(segment)) {
            Ok(())
        } else {
            Err(Error::PermissionDenied)
        }
    } else {
        Err(Error::PermissionDenied)
    }
}

fn has_write_segment(path: &str) -> bool {
    [
        "_bulk",
        "_doc",
        "_update",
        "_delete_by_query",
        "_update_by_query",
        "_reindex",
        "_forcemerge",
        "_open",
        "_close",
        "_snapshot",
    ]
    .iter()
    .any(|segment| path.contains(segment))
}

fn json_result(value: JsonValue, activity: QueryActivity) -> Result<QueryResult, Error> {
    if let Some(hits) = value
        .get("hits")
        .and_then(|hits| hits.get("hits"))
        .and_then(JsonValue::as_array)
    {
        return hits_result(hits, activity);
    }
    if let Some(count) = value.get("count").and_then(JsonValue::as_u64) {
        let count = i64::try_from(count).map_err(|_| Error::ResourceExhausted)?;
        return materialized_rows(
            vec![Column::new("count", Some("long".into()))?],
            vec![Row::new(vec![Value::Integer(count)])?],
            activity,
        );
    }
    if let Some(values) = value.get("values").and_then(JsonValue::as_array) {
        let rows = values
            .iter()
            .map(|value| Row::new(vec![json_value(value)]))
            .collect::<Result<Vec<_>, _>>()?;
        return materialized_rows(
            vec![Column::new("value", None)?],
            rows,
            activity,
        );
    }
    if let Some(aggregations) = value.get("aggregations") {
        return materialized_rows(
            vec![Column::new("aggregations", Some("object".into()))?],
            vec![Row::new(vec![Value::Text(aggregations.to_string())])?],
            activity,
        );
    }
    if let Some(items) = value.get("items").and_then(JsonValue::as_array) {
        let rows = items
            .iter()
            .map(|item| Row::new(vec![Value::Text(item.to_string())]))
            .collect::<Result<Vec<_>, _>>()?;
        return materialized_rows(
            vec![Column::new("item", Some("object".into()))?],
            rows,
            activity,
        );
    }
    match value {
        JsonValue::Array(items) => {
            if items.iter().all(JsonValue::is_number) {
                let rows = items
                    .iter()
                    .map(|value| Row::new(vec![json_value(value)]))
                    .collect::<Result<Vec<_>, _>>()?;
                return materialized_rows(vec![Column::new("value", None)?], rows, activity);
            }
            let rows = items
                .iter()
                .map(|value| Row::new(vec![Value::Text(value.to_string())]))
                .collect::<Result<Vec<_>, _>>()?;
            materialized_rows(vec![Column::new("document", Some("object".into()))?], rows, activity)
        }
        JsonValue::Object(object) => {
            let mut keys = object.keys().cloned().collect::<Vec<_>>();
            keys.sort();
            if keys.len() > MAX_COLUMNS {
                return Err(Error::ResourceExhausted);
            }
            let columns = keys
                .iter()
                .map(|key| Column::new(key.clone(), None))
                .collect::<Result<Vec<_>, _>>()?;
            let values = keys
                .iter()
                .map(|key| json_value(&object[key]))
                .collect();
            materialized_rows(columns, vec![Row::new(values)?], activity)
        }
        other => materialized_rows(
            vec![Column::new("value", None)?],
            vec![Row::new(vec![json_value(&other)])?],
            activity,
        ),
    }
}

fn hits_result(hits: &[JsonValue], activity: QueryActivity) -> Result<QueryResult, Error> {
    if hits.len() > MAX_RESULT_ROWS {
        return Err(Error::ResourceExhausted);
    }
    let columns = vec![
        Column::new("_index", Some("keyword".into()))?,
        Column::new("_id", Some("keyword".into()))?,
        Column::new("_score", Some("float".into()))?,
        Column::new("_source", Some("object".into()))?,
    ];
    let mut rows = Vec::with_capacity(hits.len());
    for hit in hits {
        let index = hit.get("_index").map_or(Value::Null, json_value);
        let id = hit.get("_id").map_or(Value::Null, json_value);
        let score = hit.get("_score").map_or(Value::Null, json_value);
        let source = hit
            .get("_source")
            .map_or(Value::Null, |source| Value::Text(source.to_string()));
        rows.push(Row::new(vec![index, id, score, source])?);
    }
    materialized_rows(columns, rows, activity)
}

fn json_value(value: &JsonValue) -> Value {
    match value {
        JsonValue::Null => Value::Null,
        JsonValue::Bool(value) => Value::Bool(*value),
        JsonValue::Number(value) => {
            if let Some(integer) = value.as_i64() {
                Value::Integer(integer)
            } else {
                value.as_f64().map_or(Value::Null, Value::Real)
            }
        }
        JsonValue::String(value) => Value::Text(value.clone()),
        JsonValue::Array(_) | JsonValue::Object(_) => Value::Text(value.to_string()),
    }
}

fn text_result(bytes: &[u8], activity: QueryActivity) -> Result<QueryResult, Error> {
    let text = std::str::from_utf8(bytes).map_err(|_| Error::Unsupported)?;
    let rows = text
        .lines()
        .map(|line| Row::new(vec![Value::Text(line.trim_end_matches('\r').to_owned())]))
        .collect::<Result<Vec<_>, _>>()?;
    if rows.len() > MAX_RESULT_ROWS {
        return Err(Error::ResourceExhausted);
    }
    materialized_rows(vec![Column::new("value", None)?], rows, activity)
}

fn response_error(status: StatusCode, bytes: &[u8]) -> Error {
    if status == StatusCode::UNAUTHORIZED {
        return Error::AuthenticationFailed;
    }
    match serde_json::from_slice::<JsonValue>(bytes) {
        Ok(value) => match value.get("error") {
            Some(error) => json_error(status, error),
            None => http::status_error(status),
        },
        Err(_) => http::status_error(status),
    }
}

fn json_error(status: StatusCode, error: &JsonValue) -> Error {
    let kind = error
        .get("type")
        .and_then(JsonValue::as_str)
        .unwrap_or_default();
    match kind {
        "index_not_found_exception" | "resource_not_found_exception" => Error::NotFound,
        "security_exception" => Error::PermissionDenied,
        "version_conflict_engine_exception" | "document_already_exists_exception" => {
            Error::Conflict
        }
        "es_rejected_execution_exception" | "circuit_breaking_exception" => {
            Error::ResourceExhausted
        }
        "parsing_exception"
        | "mapper_parsing_exception"
        | "illegal_argument_exception"
        | "query_shard_exception" => Error::InvalidInput,
        _ => http::status_error(status),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;
    use std::time::{Duration, Instant};

    #[tokio::test]
    async fn parses_search_and_request_line_queries() {
        let search = parse_query("{\"query\":{\"match_all\":{}}}", "items").unwrap();
        assert_eq!(search.method(), &Method::POST);
        assert_eq!(search.path(), "/items/_search");
        assert!(search.body().is_some());

        let request = parse_query("PUT /items/_doc/1\n{\"name\":\"alpha\"}", "items").unwrap();
        assert_eq!(request.method(), &Method::PUT);
        assert_eq!(request.path(), "/items/_doc/1");
        assert_eq!(request.body(), Some("{\"name\":\"alpha\"}"));
        assert!(parse_query("items/_search", "items").is_err());
        assert!(parse_query("TRACE /items", "items").is_err());
    }

    #[test]
    fn read_only_profiles_allow_search_and_reject_writes() {
        assert!(ensure_read_only(&Method::GET, "/_cluster/health").is_ok());
        assert!(ensure_read_only(&Method::POST, "/items/_search").is_ok());
        assert_eq!(
            ensure_read_only(&Method::PUT, "/items/_doc/1"),
            Err(Error::PermissionDenied)
        );
        assert_eq!(
            ensure_read_only(&Method::POST, "/items/_delete_by_query"),
            Err(Error::PermissionDenied)
        );
    }

    #[tokio::test]
    async fn maps_hits_to_bounded_rows() {
        let value = json!({
            "hits": {
                "total": {"value": 1},
                "hits": [{
                    "_index": "items",
                    "_id": "1",
                    "_score": 1.0,
                    "_source": {"name": "alpha"}
                }]
            }
        });
        let activity = QueryActivity::new(
            QueryControl::new(),
            Instant::now() + Duration::from_secs(5),
            Arc::new(|| ()),
        );
        let mut rows = json_result(value, activity)
            .unwrap()
            .into_rows()
            .expect("rows");
        assert_eq!(rows.columns().len(), 4);
        let page = rows.next_page().await.unwrap().expect("page");
        assert_eq!(page.len(), 1);
        assert_eq!(page.rows()[0].get(1), Some(&Value::Text("1".into())));
    }
}