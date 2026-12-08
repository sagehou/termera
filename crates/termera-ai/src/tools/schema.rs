// SPDX-License-Identifier: GPL-3.0-only

//! Validation of the JSON Schema subset used by tool definitions.
//!
//! Providers accept a JSON Schema per tool, so a tool definition is checked
//! before registration and model arguments are checked before execution. The
//! subset is deliberately small: `type`, `properties`, `required`,
//! `additionalProperties`, `items`, `enum`, `minimum`, `maximum`, `minLength`,
//! `maxLength`, `minItems` and `maxItems`. Unknown keywords are ignored for
//! validation but are kept in the schema sent to the provider.

use serde_json::Value;
use termera_domain::Error;

/// Deepest nested schema accepted.
pub const MAX_SCHEMA_DEPTH: usize = 16;
/// Largest serialized schema accepted.
pub const MAX_SCHEMA_BYTES: usize = 16_384;
/// Most properties one object schema may declare.
pub const MAX_SCHEMA_PROPERTIES: usize = 64;
/// Most enum values one schema may declare.
pub const MAX_ENUM_VALUES: usize = 256;

const TYPES: [&str; 7] = [
    "object", "array", "string", "integer", "number", "boolean", "null",
];

/// One rejected argument with the path that failed.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct SchemaIssue {
    path: String,
    reason: &'static str,
}

impl SchemaIssue {
    pub fn new(path: String, reason: &'static str) -> Self {
        Self { path, reason }
    }

    pub fn path(&self) -> &str {
        &self.path
    }

    pub const fn reason(&self) -> &'static str {
        self.reason
    }
}

/// Validate a tool schema before it is registered.
pub fn validate_schema(schema: &Value) -> Result<(), Error> {
    let encoded = serde_json::to_vec(schema).map_err(|_| Error::InvalidInput)?;
    if encoded.len() > MAX_SCHEMA_BYTES {
        return Err(Error::ResourceExhausted);
    }
    if schema.get("type").and_then(Value::as_str) != Some("object") {
        return Err(Error::InvalidInput);
    }
    check_schema(schema, 0)
}

fn check_schema(schema: &Value, depth: usize) -> Result<(), Error> {
    if depth > MAX_SCHEMA_DEPTH {
        return Err(Error::InvalidInput);
    }
    let Value::Object(object) = schema else {
        return Err(Error::InvalidInput);
    };
    if let Some(kind) = object.get("type") {
        match kind {
            Value::String(name) => {
                if !TYPES.contains(&name.as_str()) {
                    return Err(Error::InvalidInput);
                }
            }
            Value::Array(names) => {
                if names.is_empty()
                    || names
                        .iter()
                        .any(|name| name.as_str().is_none_or(|name| !TYPES.contains(&name)))
                {
                    return Err(Error::InvalidInput);
                }
            }
            _ => return Err(Error::InvalidInput),
        }
    }
    if let Some(properties) = object.get("properties") {
        let Value::Object(properties) = properties else {
            return Err(Error::InvalidInput);
        };
        if properties.len() > MAX_SCHEMA_PROPERTIES {
            return Err(Error::ResourceExhausted);
        }
        for (name, child) in properties {
            if name.is_empty() || name.len() > 64 {
                return Err(Error::InvalidInput);
            }
            check_schema(child, depth + 1)?;
        }
    }
    if let Some(required) = object.get("required") {
        let Value::Array(required) = required else {
            return Err(Error::InvalidInput);
        };
        if required.len() > MAX_SCHEMA_PROPERTIES
            || required.iter().any(|name| {
                name.as_str()
                    .is_none_or(|name| name.is_empty() || name.len() > 64)
            })
        {
            return Err(Error::InvalidInput);
        }
    }
    if let Some(additional) = object.get("additionalProperties")
        && !additional.is_boolean()
    {
        return Err(Error::InvalidInput);
    }
    if let Some(items) = object.get("items") {
        check_schema(items, depth + 1)?;
    }
    if let Some(values) = object.get("enum") {
        let Value::Array(values) = values else {
            return Err(Error::InvalidInput);
        };
        if values.is_empty() || values.len() > MAX_ENUM_VALUES {
            return Err(Error::InvalidInput);
        }
    }
    Ok(())
}

/// Validate an argument object against a registered tool schema.
pub fn validate(schema: &Value, instance: &Value) -> Result<(), SchemaIssue> {
    let mut path = String::from("$");
    check_value(schema, instance, &mut path, 0)
}

fn check_value(
    schema: &Value,
    instance: &Value,
    path: &mut String,
    depth: usize,
) -> Result<(), SchemaIssue> {
    if depth > MAX_SCHEMA_DEPTH {
        return Err(SchemaIssue::new(path.clone(), "depth"));
    }
    let Value::Object(object) = schema else {
        return Ok(());
    };
    if let Some(kind) = object.get("type")
        && !type_matches(kind, instance)
    {
        return Err(SchemaIssue::new(path.clone(), "type"));
    }
    if let Some(values) = object.get("enum").and_then(Value::as_array)
        && !values.iter().any(|candidate| candidate == instance)
    {
        return Err(SchemaIssue::new(path.clone(), "enum"));
    }
    if let Some(minimum) = object.get("minimum").and_then(Value::as_f64)
        && instance.as_f64().is_some_and(|value| value < minimum)
    {
        return Err(SchemaIssue::new(path.clone(), "minimum"));
    }
    if let Some(maximum) = object.get("maximum").and_then(Value::as_f64)
        && instance.as_f64().is_some_and(|value| value > maximum)
    {
        return Err(SchemaIssue::new(path.clone(), "maximum"));
    }
    if let Some(text) = instance.as_str() {
        let length = text.chars().count();
        if object
            .get("minLength")
            .and_then(Value::as_u64)
            .is_some_and(|minimum| length < minimum as usize)
        {
            return Err(SchemaIssue::new(path.clone(), "min_length"));
        }
        if object
            .get("maxLength")
            .and_then(Value::as_u64)
            .is_some_and(|maximum| length > maximum as usize)
        {
            return Err(SchemaIssue::new(path.clone(), "max_length"));
        }
    }
    if let Value::Object(entries) = instance {
        if let Some(required) = object.get("required").and_then(Value::as_array) {
            for name in required.iter().filter_map(Value::as_str) {
                if !entries.contains_key(name) {
                    return Err(SchemaIssue::new(format!("{path}.{name}"), "required"));
                }
            }
        }
        if let Some(properties) = object.get("properties").and_then(Value::as_object) {
            for (name, entry) in entries {
                match properties.get(name) {
                    Some(child) => {
                        path.push('.');
                        path.push_str(name);
                        check_value(child, entry, path, depth + 1)?;
                        path.truncate(path.len() - name.len() - 1);
                    }
                    None if object.get("additionalProperties") == Some(&Value::Bool(false)) => {
                        return Err(SchemaIssue::new(format!("{path}.{name}"), "additional"));
                    }
                    None => {}
                }
            }
        }
    }
    if let Value::Array(items) = instance {
        if object
            .get("minItems")
            .and_then(Value::as_u64)
            .is_some_and(|minimum| (items.len() as u64) < minimum)
        {
            return Err(SchemaIssue::new(path.clone(), "min_items"));
        }
        if object
            .get("maxItems")
            .and_then(Value::as_u64)
            .is_some_and(|maximum| items.len() as u64 > maximum)
        {
            return Err(SchemaIssue::new(path.clone(), "max_items"));
        }
        if let Some(child) = object.get("items") {
            for (index, item) in items.iter().enumerate() {
                let added = format!("[{index}]");
                path.push_str(&added);
                check_value(child, item, path, depth + 1)?;
                path.truncate(path.len() - added.len());
            }
        }
    }
    Ok(())
}

fn type_matches(kind: &Value, instance: &Value) -> bool {
    match kind {
        Value::String(name) => matches_type(name, instance),
        Value::Array(names) => names
            .iter()
            .filter_map(Value::as_str)
            .any(|name| matches_type(name, instance)),
        _ => false,
    }
}

fn matches_type(name: &str, instance: &Value) -> bool {
    match name {
        "object" => instance.is_object(),
        "array" => instance.is_array(),
        "string" => instance.is_string(),
        "integer" => instance.is_i64() || instance.is_u64(),
        "number" => instance.is_number(),
        "boolean" => instance.is_boolean(),
        "null" => instance.is_null(),
        _ => false,
    }
}

#[cfg(test)]
mod tests {
    use serde_json::json;

    use super::*;

    #[test]
    fn rejects_invalid_schemas_at_registration() {
        assert!(validate_schema(&json!({"type": "object"})).is_ok());
        assert_eq!(
            validate_schema(&json!({"type": "string"})),
            Err(Error::InvalidInput)
        );
        assert_eq!(
            validate_schema(&json!({"type": "object", "properties": []})),
            Err(Error::InvalidInput)
        );
        assert_eq!(
            validate_schema(&json!({"type": "object", "additionalProperties": {}})),
            Err(Error::InvalidInput)
        );
        assert_eq!(
            validate_schema(&json!({"type": "object", "required": [1]})),
            Err(Error::InvalidInput)
        );
    }

    #[test]
    fn validates_arguments_against_the_declared_shape() {
        let schema = json!({
            "type": "object",
            "properties": {
                "path": {"type": "string", "minLength": 1, "maxLength": 16},
                "limit": {"type": "integer", "minimum": 1, "maximum": 100},
                "mode": {"type": "string", "enum": ["read", "write"]},
                "tags": {"type": "array", "items": {"type": "string"}, "maxItems": 2},
            },
            "required": ["path"],
            "additionalProperties": false,
        });
        assert!(validate(&schema, &json!({"path": "a", "limit": 3})).is_ok());
        assert_eq!(
            validate(&schema, &json!({"limit": 3}))
                .unwrap_err()
                .reason(),
            "required"
        );
        assert_eq!(
            validate(&schema, &json!({"path": "", "limit": 3}))
                .unwrap_err()
                .reason(),
            "min_length"
        );
        assert_eq!(
            validate(&schema, &json!({"path": "a", "limit": 0}))
                .unwrap_err()
                .reason(),
            "minimum"
        );
        assert_eq!(
            validate(&schema, &json!({"path": "a", "mode": "delete"}))
                .unwrap_err()
                .reason(),
            "enum"
        );
        assert_eq!(
            validate(&schema, &json!({"path": "a", "extra": true}))
                .unwrap_err()
                .reason(),
            "additional"
        );
        assert_eq!(
            validate(&schema, &json!({"path": "a", "tags": ["x", "y", "z"]}))
                .unwrap_err()
                .reason(),
            "max_items"
        );
    }

    #[test]
    fn required_is_enforced_without_a_properties_schema() {
        let schema = json!({"type": "object", "required": ["x"]});
        assert_eq!(
            validate(&schema, &json!({})).unwrap_err().reason(),
            "required"
        );
        assert!(validate(&schema, &json!({"x": 1})).is_ok());
        assert_eq!(
            validate(&schema, &json!({"y": 1})).unwrap_err().reason(),
            "required"
        );
    }

    #[test]
    fn reports_the_failing_path() {
        let schema = json!({
            "type": "object",
            "properties": {"nested": {"type": "object", "properties": {"value": {"type": "integer"}}}},
        });
        let issue = validate(&schema, &json!({"nested": {"value": "no"}})).unwrap_err();
        assert_eq!(issue.path(), "$.nested.value");
        assert_eq!(issue.reason(), "type");
    }
}
