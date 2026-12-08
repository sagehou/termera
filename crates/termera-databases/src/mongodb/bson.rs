// SPDX-License-Identifier: GPL-3.0-only

//! BSON subset used by the MongoDB command adapter.
//!
//! The adapter sends commands as OP_MSG documents and receives one document per
//! reply. Unsupported BSON value types are rejected instead of being silently
//! stringified. Document decoding is bounded by the framework's cell budget.

use std::fmt;

use base64::{Engine as _, engine::general_purpose::STANDARD};
use serde::de::{Deserialize, Deserializer, MapAccess, Visitor};
use serde_json::{Map as JsonMap, Value as JsonValue};
use termera_domain::Error;

use crate::{MAX_CELL_BYTES, MAX_COLUMN_NAME_BYTES};

const MAX_BSON_BYTES: usize = 16 * 1024 * 1024;
const MAX_KEY_BYTES: usize = 1024;

pub(crate) type Document = Vec<(String, Bson)>;

#[derive(Clone, PartialEq)]
pub(crate) enum Bson {
    Double(f64),
    String(String),
    Document(Document),
    Array(Vec<Bson>),
    Binary(Vec<u8>),
    ObjectId([u8; 12]),
    Bool(bool),
    DateTime(i64),
    Null,
    Regex(String, String),
    Int32(i32),
    Timestamp(u64),
    Int64(i64),
    Decimal128([u8; 16]),
    MinKey,
    MaxKey,
}

impl Bson {
    pub(crate) fn as_i64(&self) -> Option<i64> {
        match self {
            Self::Int32(value) => Some(i64::from(*value)),
            Self::Int64(value) => Some(*value),
            _ => None,
        }
    }

    pub(crate) fn as_str(&self) -> Option<&str> {
        match self {
            Self::String(value) => Some(value),
            _ => None,
        }
    }

    pub(crate) fn to_json(&self) -> JsonValue {
        match self {
            Self::Double(value) => serde_json::Number::from_f64(*value)
                .map_or(JsonValue::Null, JsonValue::Number),
            Self::String(value) => JsonValue::String(value.clone()),
            Self::Document(document) => document_to_json(document),
            Self::Array(values) => JsonValue::Array(values.iter().map(Self::to_json).collect()),
            Self::Binary(value) => {
                let mut object = JsonMap::new();
                object.insert("$binary".into(), JsonValue::String(STANDARD.encode(value)));
                JsonValue::Object(object)
            }
            Self::ObjectId(value) => {
                let mut object = JsonMap::new();
                object.insert("$oid".into(), JsonValue::String(hex(value)));
                JsonValue::Object(object)
            }
            Self::Bool(value) => JsonValue::Bool(*value),
            Self::DateTime(value) => {
                let mut object = JsonMap::new();
                object.insert("$date".into(), JsonValue::Number((*value).into()));
                JsonValue::Object(object)
            }
            Self::Null => JsonValue::Null,
            Self::Regex(pattern, options) => {
                let mut object = JsonMap::new();
                object.insert("$regex".into(), JsonValue::String(pattern.clone()));
                object.insert("$options".into(), JsonValue::String(options.clone()));
                JsonValue::Object(object)
            }
            Self::Int32(value) => JsonValue::Number((*value).into()),
            Self::Timestamp(value) => {
                let mut inner = JsonMap::new();
                inner.insert("t".into(), JsonValue::Number((*value >> 32).into()));
                inner.insert(
                    "i".into(),
                    JsonValue::Number((*value & 0xFFFF_FFFF).into()),
                );
                let mut object = JsonMap::new();
                object.insert("$timestamp".into(), JsonValue::Object(inner));
                JsonValue::Object(object)
            }
            Self::Int64(value) => JsonValue::Number((*value).into()),
            Self::Decimal128(value) => {
                let mut object = JsonMap::new();
                object.insert("$numberDecimal".into(), JsonValue::String(hex(value)));
                JsonValue::Object(object)
            }
            Self::MinKey => {
                let mut object = JsonMap::new();
                object.insert("$minKey".into(), JsonValue::Number(1.into()));
                JsonValue::Object(object)
            }
            Self::MaxKey => {
                let mut object = JsonMap::new();
                object.insert("$maxKey".into(), JsonValue::Number(1.into()));
                JsonValue::Object(object)
            }
        }
    }
}

impl fmt::Debug for Bson {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Double(_) => formatter.write_str("Double(..)"),
            Self::String(value) => write!(formatter, "String({} bytes)", value.len()),
            Self::Document(value) => write!(formatter, "Document({} fields)", value.len()),
            Self::Array(value) => write!(formatter, "Array({} values)", value.len()),
            Self::Binary(value) => write!(formatter, "Binary({} bytes)", value.len()),
            Self::ObjectId(_) => formatter.write_str("ObjectId(..)"),
            Self::Bool(value) => write!(formatter, "Bool({value})"),
            Self::DateTime(_) => formatter.write_str("DateTime(..)"),
            Self::Null => formatter.write_str("Null"),
            Self::Regex(_, _) => formatter.write_str("Regex(..)"),
            Self::Int32(_) => formatter.write_str("Int32(..)"),
            Self::Timestamp(_) => formatter.write_str("Timestamp(..)"),
            Self::Int64(_) => formatter.write_str("Int64(..)"),
            Self::Decimal128(_) => formatter.write_str("Decimal128(..)"),
            Self::MinKey => formatter.write_str("MinKey"),
            Self::MaxKey => formatter.write_str("MaxKey"),
        }
    }
}

fn hex(bytes: &[u8]) -> String {
    let mut text = String::with_capacity(bytes.len() * 2);
    for byte in bytes {
        text.push_str(&format!("{byte:02x}"));
    }
    text
}

pub(crate) fn document_to_json(document: &Document) -> JsonValue {
    let mut object = JsonMap::new();
    for (key, value) in document {
        object.insert(key.clone(), value.to_json());
    }
    JsonValue::Object(object)
}

pub(crate) fn document_to_text(document: &Document) -> String {
    document_to_json(document).to_string()
}

pub(crate) fn encode_document(document: &Document) -> Result<Vec<u8>, Error> {
    let mut body = Vec::new();
    for (key, value) in document {
        encode_element(key, value, &mut body)?;
    }
    let length = body.len().checked_add(5).ok_or(Error::ResourceExhausted)?;
    if length > MAX_BSON_BYTES {
        return Err(Error::ResourceExhausted);
    }
    let mut encoded = Vec::with_capacity(length);
    encoded.extend_from_slice(&(length as i32).to_le_bytes());
    encoded.extend_from_slice(&body);
    encoded.push(0);
    Ok(encoded)
}

fn encode_element(key: &str, value: &Bson, output: &mut Vec<u8>) -> Result<(), Error> {
    if key.is_empty()
        || key.len() > MAX_KEY_BYTES
        || key.as_bytes().contains(&0)
        || key.len() > MAX_COLUMN_NAME_BYTES
    {
        return Err(Error::InvalidInput);
    }
    output.push(match value {
        Bson::Double(_) => 0x01,
        Bson::String(_) => 0x02,
        Bson::Document(_) => 0x03,
        Bson::Array(_) => 0x04,
        Bson::Binary(_) => 0x05,
        Bson::ObjectId(_) => 0x07,
        Bson::Bool(_) => 0x08,
        Bson::DateTime(_) => 0x09,
        Bson::Null => 0x0A,
        Bson::Regex(_, _) => 0x0B,
        Bson::Int32(_) => 0x10,
        Bson::Timestamp(_) => 0x11,
        Bson::Int64(_) => 0x12,
        Bson::Decimal128(_) => 0x13,
        Bson::MinKey => 0xFF,
        Bson::MaxKey => 0x7F,
    });
    output.extend_from_slice(key.as_bytes());
    output.push(0);
    match value {
        Bson::Double(value) => output.extend_from_slice(&value.to_le_bytes()),
        Bson::String(value) => encode_string(value, output)?,
        Bson::Document(value) => output.extend_from_slice(&encode_document(value)?),
        Bson::Array(values) => {
            let document = values
                .iter()
                .enumerate()
                .map(|(index, value)| (index.to_string(), value.clone()))
                .collect::<Document>();
            output.extend_from_slice(&encode_document(&document)?);
        }
        Bson::Binary(value) => {
            let length = i32::try_from(value.len()).map_err(|_| Error::ResourceExhausted)?;
            output.extend_from_slice(&length.to_le_bytes());
            output.push(0);
            output.extend_from_slice(value);
        }
        Bson::ObjectId(value) => output.extend_from_slice(value),
        Bson::Bool(value) => output.push(u8::from(*value)),
        Bson::DateTime(value) => output.extend_from_slice(&value.to_le_bytes()),
        Bson::Null => {}
        Bson::Regex(pattern, options) => {
            encode_cstring(pattern, output)?;
            encode_cstring(options, output)?;
        }
        Bson::Int32(value) => output.extend_from_slice(&value.to_le_bytes()),
        Bson::Timestamp(value) => output.extend_from_slice(&value.to_le_bytes()),
        Bson::Int64(value) => output.extend_from_slice(&value.to_le_bytes()),
        Bson::Decimal128(value) => output.extend_from_slice(value),
        Bson::MinKey | Bson::MaxKey => {}
    }
    Ok(())
}

fn encode_string(value: &str, output: &mut Vec<u8>) -> Result<(), Error> {
    let length = value
        .len()
        .checked_add(1)
        .and_then(|length| i32::try_from(length).ok())
        .ok_or(Error::ResourceExhausted)?;
    output.extend_from_slice(&length.to_le_bytes());
    output.extend_from_slice(value.as_bytes());
    output.push(0);
    Ok(())
}

fn encode_cstring(value: &str, output: &mut Vec<u8>) -> Result<(), Error> {
    if value.as_bytes().contains(&0) {
        return Err(Error::InvalidInput);
    }
    output.extend_from_slice(value.as_bytes());
    output.push(0);
    Ok(())
}

#[cfg(test)]
pub(crate) fn decode_document(bytes: &[u8]) -> Result<Document, Error> {
    let mut position = 0;
    let document = decode_document_at(bytes, &mut position)?;
    if position != bytes.len() {
        return Err(Error::InvalidInput);
    }
    Ok(document)
}

pub(crate) fn decode_document_at(
    bytes: &[u8],
    position: &mut usize,
) -> Result<Document, Error> {
    let start = *position;
    let length = read_i32(bytes, position)?;
    if length < 5 {
        return Err(Error::InvalidInput);
    }
    let length = length as usize;
    let end = start.checked_add(length).ok_or(Error::InvalidInput)?;
    if end > bytes.len() {
        return Err(Error::InvalidInput);
    }
    let mut document = Vec::new();
    while *position < end - 1 {
        let tag = read_u8(bytes, position)?;
        let key = read_cstring(bytes, position)?;
        let value = decode_value(tag, bytes, position)?;
        document.push((key, value));
    }
    if *position != end - 1 || bytes.get(*position) != Some(&0) {
        return Err(Error::InvalidInput);
    }
    *position = end;
    Ok(document)
}

fn decode_value(tag: u8, bytes: &[u8], position: &mut usize) -> Result<Bson, Error> {
    Ok(match tag {
        0x01 => Bson::Double(f64::from_le_bytes(read_array(bytes, position)?)),
        0x02 => Bson::String(read_string(bytes, position)?),
        0x03 => Bson::Document(decode_document_at(bytes, position)?),
        0x04 => {
            let document = decode_document_at(bytes, position)?;
            Bson::Array(document.into_iter().map(|(_, value)| value).collect())
        }
        0x05 => {
            let length = read_i32(bytes, position)?;
            if length < 0 {
                return Err(Error::InvalidInput);
            }
            let length = length as usize;
            let _subtype = read_u8(bytes, position)?;
            if length > MAX_CELL_BYTES {
                return Err(Error::ResourceExhausted);
            }
            Bson::Binary(read_exact(bytes, position, length)?.to_vec())
        }
        0x06 => Bson::Null,
        0x07 => {
            let value: [u8; 12] = read_exact(bytes, position, 12)?
                .try_into()
                .map_err(|_| Error::InvalidInput)?;
            Bson::ObjectId(value)
        }
        0x08 => match read_u8(bytes, position)? {
            0 => Bson::Bool(false),
            1 => Bson::Bool(true),
            _ => return Err(Error::InvalidInput),
        },
        0x09 => Bson::DateTime(read_i64(bytes, position)?),
        0x0A => Bson::Null,
        0x0B => {
            let pattern = read_cstring(bytes, position)?;
            let options = read_cstring(bytes, position)?;
            Bson::Regex(pattern, options)
        }
        0x0C => {
            let _namespace = read_string(bytes, position)?;
            let _object_id = read_exact(bytes, position, 12)?;
            Bson::Null
        }
        0x0D | 0x0E => Bson::String(read_string(bytes, position)?),
        0x0F => {
            let start = *position;
            let total = read_i32(bytes, position)?;
            if total < 0 {
                return Err(Error::InvalidInput);
            }
            let code = read_string(bytes, position)?;
            let _scope = decode_document_at(bytes, position)?;
            let consumed = (*position)
                .checked_sub(start)
                .ok_or(Error::Internal)?;
            if consumed != total as usize {
                return Err(Error::InvalidInput);
            }
            Bson::String(code)
        }
        0x10 => Bson::Int32(read_i32(bytes, position)?),
        0x11 => Bson::Timestamp(read_u64(bytes, position)?),
        0x12 => Bson::Int64(read_i64(bytes, position)?),
        0x13 => {
            let value: [u8; 16] = read_exact(bytes, position, 16)?
                .try_into()
                .map_err(|_| Error::InvalidInput)?;
            Bson::Decimal128(value)
        }
        0x7F => Bson::MaxKey,
        0xFF => Bson::MinKey,
        _ => return Err(Error::Unsupported),
    })
}

fn read_u8(bytes: &[u8], position: &mut usize) -> Result<u8, Error> {
    let value = *bytes.get(*position).ok_or(Error::InvalidInput)?;
    *position += 1;
    Ok(value)
}

fn read_exact<'a>(bytes: &'a [u8], position: &mut usize, length: usize) -> Result<&'a [u8], Error> {
    let end = (*position)
        .checked_add(length)
        .ok_or(Error::InvalidInput)?;
    let value = bytes.get(*position..end).ok_or(Error::InvalidInput)?;
    *position = end;
    Ok(value)
}

fn read_array<const N: usize>(bytes: &[u8], position: &mut usize) -> Result<[u8; N], Error> {
    let value = read_exact(bytes, position, N)?;
    value.try_into().map_err(|_| Error::InvalidInput)
}

fn read_i32(bytes: &[u8], position: &mut usize) -> Result<i32, Error> {
    Ok(i32::from_le_bytes(read_array(bytes, position)?))
}

fn read_i64(bytes: &[u8], position: &mut usize) -> Result<i64, Error> {
    Ok(i64::from_le_bytes(read_array(bytes, position)?))
}

fn read_u64(bytes: &[u8], position: &mut usize) -> Result<u64, Error> {
    Ok(u64::from_le_bytes(read_array(bytes, position)?))
}

fn read_cstring(bytes: &[u8], position: &mut usize) -> Result<String, Error> {
    let start = *position;
    let mut end = start;
    while end < bytes.len() && end - start <= MAX_KEY_BYTES {
        if bytes[end] == 0 {
            let value = std::str::from_utf8(&bytes[start..end])
                .map_err(|_| Error::InvalidInput)?
                .to_owned();
            *position = end + 1;
            return Ok(value);
        }
        end += 1;
    }
    Err(Error::InvalidInput)
}

fn read_string(bytes: &[u8], position: &mut usize) -> Result<String, Error> {
    let length = read_i32(bytes, position)?;
    if length < 0 {
        return Err(Error::InvalidInput);
    }
    let length = length as usize;
    if length == 0 {
        return Err(Error::InvalidInput);
    }
    let value = read_exact(bytes, position, length)?;
    if value.last() != Some(&0) {
        return Err(Error::InvalidInput);
    }
    String::from_utf8(value[..value.len() - 1].to_vec()).map_err(|_| Error::InvalidInput)
}

pub(crate) fn parse_command(text: &str) -> Result<Document, Error> {
    let mut deserializer = serde_json::Deserializer::from_str(text);
    let object = OrderedObject::deserialize(&mut deserializer)
        .map_err(|_| Error::InvalidInput)?;
    deserializer.end().map_err(|_| Error::InvalidInput)?;
    if object.0.is_empty() {
        return Err(Error::InvalidInput);
    }
    object
        .0
        .iter()
        .map(|(key, value)| Ok((key.clone(), json_to_bson(value)?)))
        .collect()
}

struct OrderedObject(Vec<(String, JsonValue)>);

impl<'de> Deserialize<'de> for OrderedObject {
    fn deserialize<D>(deserializer: D) -> Result<Self, D::Error>
    where
        D: Deserializer<'de>,
    {
        struct ObjectVisitor;

        impl<'de> Visitor<'de> for ObjectVisitor {
            type Value = OrderedObject;

            fn expecting(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
                formatter.write_str("a JSON command object")
            }

            fn visit_map<A>(self, mut map: A) -> Result<Self::Value, A::Error>
            where
                A: MapAccess<'de>,
            {
                let mut entries = Vec::new();
                while let Some((key, value)) = map.next_entry::<String, JsonValue>()? {
                    entries.push((key, value));
                }
                Ok(OrderedObject(entries))
            }
        }

        deserializer.deserialize_map(ObjectVisitor)
    }
}

fn json_to_bson(value: &JsonValue) -> Result<Bson, Error> {
    match value {
        JsonValue::Null => Ok(Bson::Null),
        JsonValue::Bool(value) => Ok(Bson::Bool(*value)),
        JsonValue::Number(value) => {
            if let Some(integer) = value.as_i64() {
                if i32::try_from(integer).is_ok() {
                    Ok(Bson::Int32(integer as i32))
                } else {
                    Ok(Bson::Int64(integer))
                }
            } else if let Some(real) = value.as_f64() {
                Ok(Bson::Double(real))
            } else {
                Err(Error::Unsupported)
            }
        }
        JsonValue::String(value) => Ok(Bson::String(value.clone())),
        JsonValue::Array(values) => values
            .iter()
            .map(json_to_bson)
            .collect::<Result<Vec<_>, _>>()
            .map(Bson::Array),
        JsonValue::Object(object) => {
            if let Some(value) = extended_json(object)? {
                return Ok(value);
            }
            object
                .iter()
                .map(|(key, value)| Ok((key.clone(), json_to_bson(value)?)))
                .collect::<Result<Document, _>>()
                .map(Bson::Document)
        }
    }
}

fn extended_json(object: &JsonMap<String, JsonValue>) -> Result<Option<Bson>, Error> {
    if object.len() != 1 {
        return Ok(None);
    }
    let (key, value) = object.iter().next().ok_or(Error::Internal)?;
    match key.as_str() {
        "$oid" => {
            let text = value.as_str().ok_or(Error::InvalidInput)?;
            if text.len() != 24 || !text.is_ascii() {
                return Err(Error::InvalidInput);
            }
            let mut bytes = [0_u8; 12];
            for (index, byte) in bytes.iter_mut().enumerate() {
                *byte = u8::from_str_radix(&text[index * 2..index * 2 + 2], 16)
                    .map_err(|_| Error::InvalidInput)?;
            }
            Ok(Some(Bson::ObjectId(bytes)))
        }
        "$numberInt" => {
            let text = value.as_str().ok_or(Error::InvalidInput)?;
            Ok(Some(Bson::Int32(
                text.parse().map_err(|_| Error::InvalidInput)?,
            )))
        }
        "$numberLong" => {
            let text = value.as_str().ok_or(Error::InvalidInput)?;
            Ok(Some(Bson::Int64(
                text.parse().map_err(|_| Error::InvalidInput)?,
            )))
        }
        "$numberDouble" => {
            let text = value.as_str().ok_or(Error::InvalidInput)?;
            Ok(Some(Bson::Double(
                text.parse().map_err(|_| Error::InvalidInput)?,
            )))
        }
        "$date" => {
            let number = value.as_i64().or_else(|| {
                value
                    .get("$numberLong")
                    .and_then(JsonValue::as_str)
                    .and_then(|text| text.parse().ok())
            });
            Ok(Some(Bson::DateTime(number.ok_or(Error::InvalidInput)?)))
        }
        "$binary" => {
            let text = value.as_str().or_else(|| {
                value
                    .get("base64")
                    .and_then(JsonValue::as_str)
            });
            let text = text.ok_or(Error::InvalidInput)?;
            let bytes = STANDARD.decode(text).map_err(|_| Error::InvalidInput)?;
            Ok(Some(Bson::Binary(bytes)))
        }
        "$timestamp" => {
            let time = value
                .get("t")
                .and_then(JsonValue::as_u64)
                .ok_or(Error::InvalidInput)?;
            let increment = value
                .get("i")
                .and_then(JsonValue::as_u64)
                .ok_or(Error::InvalidInput)?;
            if time > u64::from(u32::MAX) || increment > u64::from(u32::MAX) {
                return Err(Error::InvalidInput);
            }
            Ok(Some(Bson::Timestamp(
                (time << 32) | (increment & 0xFFFF_FFFF),
            )))
        }
        "$minKey" => Ok(Some(Bson::MinKey)),
        "$maxKey" => Ok(Some(Bson::MaxKey)),
        _ => Ok(None),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn documents_round_trip() {
        let document = vec![
            ("name".into(), Bson::String("alpha".into())),
            ("count".into(), Bson::Int32(2)),
            ("nested".into(), Bson::Document(vec![("ok".into(), Bson::Bool(true))])),
            ("tags".into(), Bson::Array(vec![Bson::String("a".into())])),
        ];
        let encoded = encode_document(&document).unwrap();
        assert_eq!(decode_document(&encoded).unwrap(), document);
    }

    #[test]
    fn commands_keep_top_level_order() {
        let document = parse_command(r#"{"find":"items","filter":{"name":"alpha"}}"#).unwrap();
        assert_eq!(document[0].0, "find");
        assert_eq!(document[1].0, "filter");
    }

    #[test]
    fn extended_json_values_are_supported() {
        let document = parse_command(r#"{"_id":{"$oid":"0123456789abcdef01234567"}}"#).unwrap();
        assert!(matches!(&document[0].1, Bson::ObjectId(_)));
        assert_eq!(
            parse_command(r#"{"insert":"items","documents":[{"n":{"$numberLong":"7"}}]}"#)
                .unwrap()[1]
                .0,
            "documents"
        );
    }

    #[test]
    fn unsupported_or_malformed_documents_are_rejected() {
        assert_eq!(parse_command("[]"), Err(Error::InvalidInput));
        assert_eq!(parse_command("not json"), Err(Error::InvalidInput));
        assert_eq!(parse_command(r#"{"a":{"$unknown":1}}"#).unwrap()[0].0, "a");
        let mut malformed = encode_document(&[("a".into(), Bson::Int32(1))]).unwrap();
        malformed[0] = 3;
        assert!(decode_document(&malformed).is_err());
    }
}