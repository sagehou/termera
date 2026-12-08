// SPDX-License-Identifier: GPL-3.0-only

//! JSON-RPC 2.0 frames for the Model Context Protocol.

use std::fmt;

use serde_json::{Value, json};
use termera_domain::Error;

/// The JSON-RPC version every frame carries.
pub const JSONRPC_VERSION: &str = "2.0";
/// The request could not be parsed as JSON.
pub const PARSE_ERROR: i64 = -32700;
/// The frame is not a valid JSON-RPC request.
pub const INVALID_REQUEST: i64 = -32600;
/// The server does not implement the method.
pub const METHOD_NOT_FOUND: i64 = -32601;
/// The parameters are not valid for the method.
pub const INVALID_PARAMS: i64 = -32602;
/// The server failed while handling the request.
pub const INTERNAL_ERROR: i64 = -32603;
/// The request was cancelled by the client.
pub const REQUEST_CANCELLED: i64 = -32800;
/// The client is not authorized for this server.
pub const UNAUTHORIZED: i64 = -32001;

/// A request identifier.
#[derive(Clone, Debug, Eq, Hash, PartialEq)]
pub enum JsonRpcId {
    Number(u64),
    String(String),
}

impl JsonRpcId {
    pub fn from_value(value: &Value) -> Option<Self> {
        match value {
            Value::Number(number) => number.as_u64().map(Self::Number),
            Value::String(text) => {
                if text.is_empty() || text.len() > 64 || text.chars().any(char::is_control) {
                    None
                } else {
                    Some(Self::String(text.clone()))
                }
            }
            _ => None,
        }
    }

    pub fn to_value(&self) -> Value {
        match self {
            Self::Number(number) => json!(number),
            Self::String(text) => json!(text),
        }
    }
}

impl fmt::Display for JsonRpcId {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Number(number) => write!(formatter, "{number}"),
            Self::String(text) => formatter.write_str(text),
        }
    }
}

/// A JSON-RPC error object.
#[derive(Clone, Debug, PartialEq)]
pub struct JsonRpcError {
    code: i64,
    message: String,
    data: Option<Value>,
}

impl JsonRpcError {
    pub fn new(code: i64, message: impl Into<String>) -> Self {
        Self {
            code,
            message: message.into(),
            data: None,
        }
    }

    pub fn with_data(mut self, data: Value) -> Self {
        self.data = Some(data);
        self
    }

    pub const fn code(&self) -> i64 {
        self.code
    }

    pub fn message(&self) -> &str {
        &self.message
    }

    pub fn data(&self) -> Option<&Value> {
        self.data.as_ref()
    }

    pub fn to_value(&self) -> Value {
        let mut value = json!({"code": self.code, "message": &self.message});
        if let Some(data) = &self.data {
            value["data"] = data.clone();
        }
        value
    }

    /// Map a protocol error onto the domain error a caller can act on.
    pub const fn domain_error(&self) -> Error {
        match self.code {
            PARSE_ERROR | INVALID_REQUEST | INVALID_PARAMS => Error::InvalidInput,
            METHOD_NOT_FOUND => Error::Unsupported,
            REQUEST_CANCELLED => Error::Cancelled,
            UNAUTHORIZED => Error::PermissionDenied,
            _ => Error::Unavailable,
        }
    }
}

/// A request that expects a response.
#[derive(Clone, Debug, PartialEq)]
pub struct JsonRpcRequest {
    id: JsonRpcId,
    method: String,
    params: Option<Value>,
}

impl JsonRpcRequest {
    pub fn new(id: JsonRpcId, method: &str, params: Option<Value>) -> Result<Self, Error> {
        if !valid_method(method) {
            return Err(Error::InvalidInput);
        }
        Ok(Self {
            id,
            method: method.to_owned(),
            params,
        })
    }

    pub fn id(&self) -> &JsonRpcId {
        &self.id
    }

    pub fn method(&self) -> &str {
        &self.method
    }

    pub fn params(&self) -> Option<&Value> {
        self.params.as_ref()
    }

    pub fn to_value(&self) -> Value {
        let mut value = json!({
            "jsonrpc": JSONRPC_VERSION,
            "id": self.id.to_value(),
            "method": &self.method,
        });
        if let Some(params) = &self.params {
            value["params"] = params.clone();
        }
        value
    }
}

/// A notification, which has no response.
#[derive(Clone, Debug, PartialEq)]
pub struct JsonRpcNotification {
    method: String,
    params: Option<Value>,
}

impl JsonRpcNotification {
    pub fn new(method: &str, params: Option<Value>) -> Result<Self, Error> {
        if !valid_method(method) {
            return Err(Error::InvalidInput);
        }
        Ok(Self {
            method: method.to_owned(),
            params,
        })
    }

    pub fn method(&self) -> &str {
        &self.method
    }

    pub fn params(&self) -> Option<&Value> {
        self.params.as_ref()
    }

    pub fn to_value(&self) -> Value {
        let mut value = json!({
            "jsonrpc": JSONRPC_VERSION,
            "method": &self.method,
        });
        if let Some(params) = &self.params {
            value["params"] = params.clone();
        }
        value
    }
}

/// A response to a request.
#[derive(Clone, Debug, PartialEq)]
pub struct JsonRpcResponse {
    id: JsonRpcId,
    result: Option<Value>,
    error: Option<JsonRpcError>,
}

impl JsonRpcResponse {
    pub fn success(id: JsonRpcId, result: Value) -> Self {
        Self {
            id,
            result: Some(result),
            error: None,
        }
    }

    pub fn failure(id: JsonRpcId, error: JsonRpcError) -> Self {
        Self {
            id,
            result: None,
            error: Some(error),
        }
    }

    pub fn id(&self) -> &JsonRpcId {
        &self.id
    }

    pub fn result(&self) -> Option<&Value> {
        self.result.as_ref()
    }

    pub fn error(&self) -> Option<&JsonRpcError> {
        self.error.as_ref()
    }

    pub fn to_value(&self) -> Value {
        let mut value = json!({"jsonrpc": JSONRPC_VERSION, "id": self.id.to_value()});
        match (&self.result, &self.error) {
            (Some(result), _) => value["result"] = result.clone(),
            (None, Some(error)) => value["error"] = error.to_value(),
            (None, None) => value["result"] = Value::Null,
        }
        value
    }
}

/// One parsed frame.
#[derive(Clone, Debug, PartialEq)]
pub enum JsonRpcFrame {
    Request(JsonRpcRequest),
    Notification(JsonRpcNotification),
    Response(JsonRpcResponse),
}

/// Parse one frame from raw bytes.
pub fn parse_bytes(bytes: &[u8], max_bytes: usize) -> Result<JsonRpcFrame, JsonRpcError> {
    if bytes.len() > max_bytes {
        return Err(JsonRpcError::new(PARSE_ERROR, "frame is too large"));
    }
    let value: Value = serde_json::from_slice(bytes)
        .map_err(|_| JsonRpcError::new(PARSE_ERROR, "invalid JSON"))?;
    parse_value(value)
}

/// Parse one already-decoded JSON value.
pub fn parse_value(value: Value) -> Result<JsonRpcFrame, JsonRpcError> {
    let Value::Object(mut object) = value else {
        return Err(JsonRpcError::new(
            INVALID_REQUEST,
            "frame must be an object",
        ));
    };
    if object.get("jsonrpc").and_then(Value::as_str) != Some(JSONRPC_VERSION) {
        return Err(JsonRpcError::new(
            INVALID_REQUEST,
            "unsupported JSON-RPC version",
        ));
    }
    let id = object.get("id").cloned();
    let method = object.remove("method");
    let params = object.remove("params");
    match (id, method) {
        (Some(id), Some(method)) => {
            let id = JsonRpcId::from_value(&id)
                .ok_or_else(|| JsonRpcError::new(INVALID_REQUEST, "invalid id"))?;
            let method = method
                .as_str()
                .filter(|method| valid_method(method))
                .ok_or_else(|| JsonRpcError::new(INVALID_REQUEST, "invalid method"))?;
            Ok(JsonRpcFrame::Request(JsonRpcRequest {
                id,
                method: method.to_owned(),
                params,
            }))
        }
        (None, Some(method)) => {
            let method = method
                .as_str()
                .filter(|method| valid_method(method))
                .ok_or_else(|| JsonRpcError::new(INVALID_REQUEST, "invalid method"))?;
            Ok(JsonRpcFrame::Notification(JsonRpcNotification {
                method: method.to_owned(),
                params,
            }))
        }
        (Some(id), None) => {
            let id = JsonRpcId::from_value(&id)
                .ok_or_else(|| JsonRpcError::new(INVALID_REQUEST, "invalid id"))?;
            let result = object.remove("result");
            let error = object.remove("error");
            if result.is_some() && error.is_some() {
                return Err(JsonRpcError::new(
                    INVALID_REQUEST,
                    "response has result and error",
                ));
            }
            if result.is_none() && error.is_none() {
                return Err(JsonRpcError::new(
                    INVALID_REQUEST,
                    "response has no result or error",
                ));
            }
            let error = match error {
                Some(error) => Some(parse_error(error)?),
                None => None,
            };
            Ok(JsonRpcFrame::Response(JsonRpcResponse {
                id,
                result,
                error,
            }))
        }
        (None, None) => Err(JsonRpcError::new(INVALID_REQUEST, "missing method and id")),
    }
}

fn parse_error(value: Value) -> Result<JsonRpcError, JsonRpcError> {
    let Value::Object(object) = value else {
        return Err(JsonRpcError::new(INVALID_REQUEST, "invalid error object"));
    };
    let code = object
        .get("code")
        .and_then(Value::as_i64)
        .ok_or_else(|| JsonRpcError::new(INVALID_REQUEST, "invalid error code"))?;
    let message = object
        .get("message")
        .and_then(Value::as_str)
        .filter(|message| message.len() <= 512 && !message.chars().any(char::is_control))
        .ok_or_else(|| JsonRpcError::new(INVALID_REQUEST, "invalid error message"))?;
    Ok(JsonRpcError {
        code,
        message: message.to_owned(),
        data: object.get("data").cloned(),
    })
}

fn valid_method(method: &str) -> bool {
    !method.is_empty()
        && method.len() <= 128
        && method
            .bytes()
            .all(|byte| byte.is_ascii_alphanumeric() || matches!(byte, b'/' | b'_' | b'-' | b'.'))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn requests_round_trip_through_json() {
        let request = JsonRpcRequest::new(
            JsonRpcId::Number(7),
            "tools/call",
            Some(json!({"name": "terminal.read", "arguments": {}})),
        )
        .unwrap();
        let encoded = serde_json::to_vec(&request.to_value()).unwrap();
        let frame = parse_bytes(&encoded, 4096).unwrap();
        let JsonRpcFrame::Request(decoded) = frame else {
            panic!("expected a request");
        };
        assert_eq!(decoded.id(), &JsonRpcId::Number(7));
        assert_eq!(decoded.method(), "tools/call");
    }

    #[test]
    fn notifications_responses_and_errors_parse() {
        let notification = parse_value(json!({
            "jsonrpc": "2.0",
            "method": "notifications/cancelled",
            "params": {"requestId": 1, "reason": "timeout"},
        }))
        .unwrap();
        assert!(matches!(notification, JsonRpcFrame::Notification(_)));

        let response = parse_value(json!({
            "jsonrpc": "2.0",
            "id": "abc",
            "error": {"code": -32601, "message": "method not found"},
        }))
        .unwrap();
        let JsonRpcFrame::Response(response) = response else {
            panic!("expected a response");
        };
        assert_eq!(response.error().unwrap().code(), METHOD_NOT_FOUND);
        assert_eq!(response.error().unwrap().domain_error(), Error::Unsupported);
    }

    #[test]
    fn malformed_frames_are_rejected() {
        for value in [
            json!([]),
            json!({"jsonrpc": "1.0", "id": 1, "method": "ping"}),
            json!({"jsonrpc": "2.0", "id": 1}),
            json!({"jsonrpc": "2.0", "id": 1, "method": "bad method"}),
            json!({"jsonrpc": "2.0", "id": 1, "result": {}, "error": {"code": 1, "message": "x"}}),
            json!({"jsonrpc": "2.0", "id": -1, "method": "ping"}),
        ] {
            assert!(parse_value(value).is_err());
        }
        assert!(parse_bytes(b"not json", 1024).is_err());
        assert_eq!(parse_bytes(b"{}", 1).unwrap_err().code(), PARSE_ERROR);
    }

    #[test]
    fn response_values_carry_exactly_one_outcome() {
        let value = JsonRpcResponse::success(JsonRpcId::Number(1), json!({})).to_value();
        assert!(value.get("result").is_some());
        assert!(value.get("error").is_none());
        let value = JsonRpcResponse::failure(
            JsonRpcId::String("a".to_owned()),
            JsonRpcError::new(INVALID_PARAMS, "bad"),
        )
        .to_value();
        assert!(value.get("result").is_none());
        assert_eq!(value["error"]["code"], INVALID_PARAMS);
    }
}
