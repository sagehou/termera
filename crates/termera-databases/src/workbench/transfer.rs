// SPDX-License-Identifier: GPL-3.0-only

//! Bounded CSV and JSON export plus transactional CSV import.
//!
//! Export consumes one [`RowSet`] and streams chunks to a caller-supplied sink;
//! no intermediate file or unbounded buffer is created. CSV import parses a
//! bounded document, binds every value as a parameter, and applies batches in
//! one transaction so a malformed row cannot leave a partial import.

use std::collections::BTreeSet;

use base64::Engine as _;
use serde_json::Value as JsonValue;
use termera_domain::{Error, RequestContext};

use super::{
    sql::{SqlTable, is_sql_engine, placeholders, quote_identifier, validate_identifier},
    transaction::{Transaction, rollback_after_error},
};
use crate::{
    DatabaseCapabilities, DatabaseConnection, MAX_BATCH_ROWS, MAX_CELL_BYTES, MAX_PARAMETERS,
    MAX_ROW_BYTES, Parameters, Query, QueryControl, QueryResult, Row, RowSet, Value,
};

/// Maximum bytes accepted for one CSV import document or one export budget.
pub const MAX_TRANSFER_BYTES: usize = 16 * 1024 * 1024;

/// Maximum records accepted by one CSV import or emitted by one export.
pub const MAX_TRANSFER_ROWS: usize = 100_000;

/// Maximum columns accepted by one CSV import.
pub const MAX_TRANSFER_COLUMNS: usize = 256;

const DEFAULT_NULL_TEXT: &str = "\\N";
const DEFAULT_IMPORT_BATCH_ROWS: usize = 128;

/// CSV export behavior. Formula guarding is enabled by default so a cell that
/// begins with `=`, `+`, `-`, `@`, tab or carriage return cannot execute as a
/// spreadsheet formula. Disable it for an exact byte-preserving round trip.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct CsvExportOptions {
    pub include_header: bool,
    pub formula_guard: bool,
    pub null_text: String,
    pub max_rows: Option<u64>,
    pub max_bytes: Option<u64>,
}

impl Default for CsvExportOptions {
    fn default() -> Self {
        Self {
            include_header: true,
            formula_guard: true,
            null_text: DEFAULT_NULL_TEXT.to_owned(),
            max_rows: None,
            max_bytes: None,
        }
    }
}

/// JSON export behavior. The document is a streamed object with `columns` and
/// `rows` arrays; bytes are base64 strings.
#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
pub struct JsonExportOptions {
    pub max_rows: Option<u64>,
    pub max_bytes: Option<u64>,
}

/// The bounded result of one export.
#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
pub struct ExportSummary {
    rows: u64,
    bytes: u64,
    truncated: bool,
}

impl ExportSummary {
    pub const fn rows(self) -> u64 {
        self.rows
    }

    pub const fn bytes(self) -> u64 {
        self.bytes
    }

    pub const fn is_truncated(self) -> bool {
        self.truncated
    }
}

/// CSV import behavior. With `has_header`, the first record supplies column
/// names and `columns` must be empty. Without a header, `columns` is required.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct CsvImportOptions {
    pub has_header: bool,
    pub columns: Vec<String>,
    pub null_text: Option<String>,
    pub batch_rows: usize,
    pub max_rows: usize,
}

impl Default for CsvImportOptions {
    fn default() -> Self {
        Self {
            has_header: true,
            columns: Vec::new(),
            null_text: Some(DEFAULT_NULL_TEXT.to_owned()),
            batch_rows: DEFAULT_IMPORT_BATCH_ROWS,
            max_rows: MAX_TRANSFER_ROWS,
        }
    }
}

/// The committed result of one CSV import.
#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
pub struct CsvImportSummary {
    rows: u64,
    batches: u64,
}

impl CsvImportSummary {
    pub const fn rows(self) -> u64 {
        self.rows
    }

    pub const fn batches(self) -> u64 {
        self.batches
    }
}

/// Stream a query result as CSV. The sink receives complete header and row
/// lines; a limit stops before the next row so partial records are never
/// emitted.
pub async fn export_csv<F>(
    mut rows: RowSet,
    options: &CsvExportOptions,
    mut sink: F,
) -> Result<ExportSummary, Error>
where
    F: FnMut(&[u8]) -> Result<(), Error>,
{
    let columns = rows.columns().to_vec();
    let mut summary = ExportSummary::default();
    if columns.is_empty() {
        return Ok(summary);
    }
    if options.include_header {
        let mut header = String::new();
        for (index, column) in columns.iter().enumerate() {
            if index > 0 {
                header.push(',');
            }
            write_csv_field(column.name(), options.formula_guard, &mut header);
        }
        header.push('\n');
        if !within_limit(summary.bytes, header.len(), options.max_bytes) {
            summary.truncated = true;
            return Ok(summary);
        }
        sink(header.as_bytes())?;
        summary.bytes = summary.bytes.saturating_add(byte_count(header.len()));
    }

    'pages: loop {
        let Some(page) = rows.next_page().await? else {
            break;
        };
        for row in page.into_rows() {
            if options
                .max_rows
                .is_some_and(|max_rows| summary.rows >= max_rows)
            {
                summary.truncated = true;
                break 'pages;
            }
            let mut line = String::new();
            encode_csv_row(&row, options, &mut line);
            if !within_limit(summary.bytes, line.len(), options.max_bytes) {
                summary.truncated = true;
                break 'pages;
            }
            sink(line.as_bytes())?;
            summary.bytes = summary.bytes.saturating_add(byte_count(line.len()));
            summary.rows = summary.rows.saturating_add(1);
        }
    }
    Ok(summary)
}

/// Stream a query result as one JSON object. The prefix is written before the
/// first page; each row is one JSON array, so a column name appears once even
/// when two result columns share a name.
pub async fn export_json<F>(
    mut rows: RowSet,
    options: &JsonExportOptions,
    mut sink: F,
) -> Result<ExportSummary, Error>
where
    F: FnMut(&[u8]) -> Result<(), Error>,
{
    let names = rows
        .columns()
        .iter()
        .map(|column| JsonValue::String(column.name().to_owned()))
        .collect::<Vec<_>>();
    let names = serde_json::to_string(&names).map_err(|_| Error::Internal)?;
    let prefix = format!("{{\"columns\":{names},\"rows\":[");
    let mut summary = ExportSummary::default();
    if !within_limit(summary.bytes, prefix.len(), options.max_bytes) {
        summary.truncated = true;
        return Ok(summary);
    }
    sink(prefix.as_bytes())?;
    summary.bytes = summary.bytes.saturating_add(byte_count(prefix.len()));

    let mut first = true;
    'pages: loop {
        let Some(page) = rows.next_page().await? else {
            break;
        };
        for row in page.into_rows() {
            if options
                .max_rows
                .is_some_and(|max_rows| summary.rows >= max_rows)
            {
                summary.truncated = true;
                break 'pages;
            }
            let values = row.values().iter().map(json_value).collect::<Vec<_>>();
            let encoded = serde_json::to_string(&values).map_err(|_| Error::Internal)?;
            let chunk = if first {
                encoded
            } else {
                format!(",{encoded}")
            };
            if !within_limit(summary.bytes, chunk.len(), options.max_bytes) {
                summary.truncated = true;
                break 'pages;
            }
            sink(chunk.as_bytes())?;
            summary.bytes = summary.bytes.saturating_add(byte_count(chunk.len()));
            summary.rows = summary.rows.saturating_add(1);
            first = false;
        }
    }
    let suffix = "]}";
    sink(suffix.as_bytes())?;
    summary.bytes = summary.bytes.saturating_add(byte_count(suffix.len()));
    Ok(summary)
}

/// Parse a bounded CSV document and insert its rows into one table in one
/// transaction. Every field is bound as a parameter; identifiers are quoted.
/// A row that affects anything other than one row aborts the whole import.
pub async fn import_csv(
    connection: &dyn DatabaseConnection,
    read_only: bool,
    table: &SqlTable,
    csv: &str,
    options: &CsvImportOptions,
    request: RequestContext<'_>,
    control: &QueryControl,
) -> Result<CsvImportSummary, Error> {
    request.check()?;
    if control.is_cancelled() {
        return Err(Error::Cancelled);
    }
    if read_only {
        return Err(Error::PermissionDenied);
    }
    let engine = connection.engine();
    if !is_sql_engine(engine) {
        return Err(Error::Unsupported);
    }
    if !connection
        .capabilities()
        .contains(DatabaseCapabilities::TRANSACTIONS)
    {
        return Err(Error::Unsupported);
    }
    let table_sql = table.render(engine)?;
    if csv.len() > MAX_TRANSFER_BYTES {
        return Err(Error::ResourceExhausted);
    }
    let records = parse_csv(csv)?;
    let (columns, rows) = if options.has_header {
        if !options.columns.is_empty() {
            return Err(Error::InvalidInput);
        }
        let Some((header, data)) = records.split_first() else {
            return Ok(CsvImportSummary::default());
        };
        (header.clone(), data)
    } else {
        (options.columns.clone(), records.as_slice())
    };
    validate_columns(&columns)?;
    if rows.len() > options.max_rows {
        return Err(Error::ResourceExhausted);
    }
    if rows.is_empty() {
        return Ok(CsvImportSummary::default());
    }
    for row in rows {
        if row.len() != columns.len() {
            return Err(Error::InvalidInput);
        }
    }
    let parameter_budget = MAX_PARAMETERS / columns.len();
    if parameter_budget == 0 {
        return Err(Error::ResourceExhausted);
    }
    let batch_rows = options
        .batch_rows
        .clamp(1, MAX_BATCH_ROWS)
        .min(parameter_budget);
    let columns_sql = columns
        .iter()
        .map(|column| quote_identifier(engine, column))
        .collect::<Result<Vec<_>, _>>()?
        .join(", ");
    let tuple = format!("({})", placeholders(engine, columns.len()));
    let transaction = Transaction::begin(connection, request, control).await?;
    let mut batches = 0_u64;
    for chunk in rows.chunks(batch_rows) {
        let mut values = Vec::with_capacity(chunk.len().saturating_mul(columns.len()));
        let mut tuples = Vec::with_capacity(chunk.len());
        for row in chunk {
            tuples.push(tuple.clone());
            for field in row {
                values.push(match options.null_text.as_deref() {
                    Some(null_text) if field.as_str() == null_text => Value::Null,
                    _ => Value::Text(field.clone()),
                });
            }
        }
        let sql = format!(
            "INSERT INTO {table_sql} ({columns_sql}) VALUES {}",
            tuples.join(", ")
        );
        let parameters = match Parameters::positional(values) {
            Ok(parameters) => parameters,
            Err(error) => {
                return Err(rollback_after_error(transaction, request, control, error).await);
            }
        };
        let query = match Query::new(sql, parameters) {
            Ok(query) => query,
            Err(error) => {
                return Err(rollback_after_error(transaction, request, control, error).await);
            }
        };
        let result = match transaction.execute(request, control, query).await {
            Ok(result) => result,
            Err(error) => {
                return Err(rollback_after_error(transaction, request, control, error).await);
            }
        };
        let affected = match result {
            QueryResult::Affected(update) => update.rows_affected(),
            QueryResult::Rows(mut result_rows) => {
                let mut count = 0_u64;
                loop {
                    match result_rows.next_page().await {
                        Ok(Some(page)) => {
                            count = count.saturating_add(byte_count(page.len()));
                        }
                        Ok(None) => break,
                        Err(error) => {
                            return Err(
                                rollback_after_error(transaction, request, control, error).await
                            );
                        }
                    }
                }
                count
            }
        };
        if affected != byte_count(chunk.len()) {
            if transaction.rollback(request, control).await.is_err() {
                return Err(Error::OutcomeUnknown);
            }
            return Err(Error::Internal);
        }
        batches = batches.saturating_add(1);
    }
    transaction.commit(request, control).await?;
    Ok(CsvImportSummary {
        rows: byte_count(rows.len()),
        batches,
    })
}

fn encode_csv_row(row: &Row, options: &CsvExportOptions, output: &mut String) {
    for (index, value) in row.values().iter().enumerate() {
        if index > 0 {
            output.push(',');
        }
        if value.is_null() {
            write_csv_field(&options.null_text, false, output);
        } else {
            let text = value_text(value);
            let guard = options.formula_guard && matches!(value, Value::Text(_));
            write_csv_field(&text, guard, output);
        }
    }
    output.push('\n');
}

fn value_text(value: &Value) -> String {
    match value {
        Value::Null => String::new(),
        Value::Integer(value) => value.to_string(),
        Value::Real(value) => value.to_string(),
        Value::Text(value) => value.clone(),
        Value::Bytes(value) => base64::engine::general_purpose::STANDARD.encode(value),
        Value::Bool(value) => value.to_string(),
    }
}

fn json_value(value: &Value) -> JsonValue {
    match value {
        Value::Null => JsonValue::Null,
        Value::Integer(value) => JsonValue::Number((*value).into()),
        Value::Real(value) => serde_json::Number::from_f64(*value)
            .map_or_else(|| JsonValue::String(value.to_string()), JsonValue::Number),
        Value::Text(value) => JsonValue::String(value.clone()),
        Value::Bytes(value) => JsonValue::String(
            base64::engine::general_purpose::STANDARD.encode(value),
        ),
        Value::Bool(value) => JsonValue::Bool(*value),
    }
}

fn write_csv_field(text: &str, formula_guard: bool, output: &mut String) {
    let guarded = formula_guard
        && text
            .chars()
            .next()
            .is_some_and(|character| matches!(character, '=' | '+' | '-' | '@' | '\t' | '\r'));
    let mut prefixed = String::new();
    let text = if guarded {
        prefixed.push('\'');
        prefixed.push_str(text);
        prefixed.as_str()
    } else {
        text
    };
    let quote = text.contains([',', '"', '\r', '\n'])
        || text.starts_with(' ')
        || text.ends_with(' ');
    if quote {
        output.push('"');
        for character in text.chars() {
            if character == '"' {
                output.push('"');
            }
            output.push(character);
        }
        output.push('"');
    } else {
        output.push_str(text);
    }
}

fn within_limit(bytes: u64, addition: usize, limit: Option<u64>) -> bool {
    limit.is_none_or(|limit| {
        bytes.saturating_add(byte_count(addition)) <= limit
    })
}

fn byte_count(value: usize) -> u64 {
    u64::try_from(value).unwrap_or(u64::MAX)
}

fn validate_columns(columns: &[String]) -> Result<(), Error> {
    if columns.is_empty() || columns.len() > MAX_TRANSFER_COLUMNS {
        return Err(Error::InvalidInput);
    }
    let mut names = BTreeSet::new();
    for column in columns {
        validate_identifier(column)?;
        if !names.insert(column.as_str()) {
            return Err(Error::InvalidInput);
        }
    }
    Ok(())
}

fn parse_csv(input: &str) -> Result<Vec<Vec<String>>, Error> {
    let input = input.strip_prefix('\u{feff}').unwrap_or(input);
    if input.is_empty() {
        return Ok(Vec::new());
    }
    let mut records = Vec::new();
    let mut record = Vec::new();
    let mut field = String::new();
    let mut in_quotes = false;
    let mut after_quote = false;
    let mut field_started = false;
    let mut characters = input.chars().peekable();
    while let Some(character) = characters.next() {
        if in_quotes {
            match character {
                '"' => {
                    if characters.peek() == Some(&'"') {
                        characters.next();
                        field.push('"');
                    } else {
                        in_quotes = false;
                        after_quote = true;
                    }
                }
                _ => field.push(character),
            }
            if field.len() > MAX_CELL_BYTES {
                return Err(Error::ResourceExhausted);
            }
            continue;
        }
        if after_quote {
            match character {
                ',' => {
                    push_field(&mut record, &mut field)?;
                    field_started = false;
                    after_quote = false;
                }
                '\r' => {
                    if characters.peek() == Some(&'\n') {
                        characters.next();
                    }
                    push_field(&mut record, &mut field)?;
                    end_record(&mut records, &mut record)?;
                    field_started = false;
                    after_quote = false;
                }
                '\n' => {
                    push_field(&mut record, &mut field)?;
                    end_record(&mut records, &mut record)?;
                    field_started = false;
                    after_quote = false;
                }
                _ => return Err(Error::InvalidInput),
            }
            continue;
        }
        match character {
            '"' => {
                if field_started || !field.is_empty() {
                    return Err(Error::InvalidInput);
                }
                in_quotes = true;
                field_started = true;
            }
            ',' => {
                push_field(&mut record, &mut field)?;
                field_started = false;
            }
            '\r' => {
                if characters.peek() == Some(&'\n') {
                    characters.next();
                }
                push_field(&mut record, &mut field)?;
                end_record(&mut records, &mut record)?;
                field_started = false;
            }
            '\n' => {
                push_field(&mut record, &mut field)?;
                end_record(&mut records, &mut record)?;
                field_started = false;
            }
            _ => {
                field.push(character);
                field_started = true;
                if field.len() > MAX_CELL_BYTES {
                    return Err(Error::ResourceExhausted);
                }
            }
        }
    }
    if in_quotes {
        return Err(Error::InvalidInput);
    }
    if after_quote || field_started || !field.is_empty() || !record.is_empty() {
        push_field(&mut record, &mut field)?;
        end_record(&mut records, &mut record)?;
    }
    Ok(records)
}

fn push_field(record: &mut Vec<String>, field: &mut String) -> Result<(), Error> {
    if record.len() >= MAX_TRANSFER_COLUMNS {
        return Err(Error::ResourceExhausted);
    }
    if field.len() > MAX_CELL_BYTES {
        return Err(Error::ResourceExhausted);
    }
    record.push(std::mem::take(field));
    Ok(())
}

fn end_record(
    records: &mut Vec<Vec<String>>,
    record: &mut Vec<String>,
) -> Result<(), Error> {
    let row_bytes = record.iter().map(|field| field.len() + 8).sum::<usize>();
    if row_bytes > MAX_ROW_BYTES {
        return Err(Error::ResourceExhausted);
    }
    if records.len() >= MAX_TRANSFER_ROWS {
        return Err(Error::ResourceExhausted);
    }
    records.push(std::mem::take(record));
    Ok(())
}

#[cfg(test)]
mod tests {
    use std::{
        sync::Arc,
        time::{Duration, Instant},
    };

    use tokio::sync::mpsc;

    use super::*;
    use crate::{
        Column, QueryActivity, QueryResult, RowPage, RowStream, Value,
    };

    fn row(values: Vec<Value>) -> Row {
        Row::new(values).unwrap()
    }

    fn row_set(columns: Vec<Column>, rows: Vec<Row>) -> RowSet {
        let activity = QueryActivity::new(
            QueryControl::new(),
            Instant::now() + Duration::from_secs(30),
            Arc::new(|| {}),
        );
        let (sender, receiver) = mpsc::channel(4);
        tokio::spawn(async move {
            let page = RowPage::new(rows, true).unwrap();
            let _ = sender.send(Ok(page)).await;
        });
        QueryResult::rows(columns, RowStream::new(receiver, activity))
            .unwrap()
            .into_rows()
            .unwrap()
    }

    #[test]
    fn csv_parser_handles_quotes_embedded_newlines_and_crlf() {
        let records = parse_csv("a,b\r\n\"x,y\",\"q\"\"z\"\r\n\"line\nbreak\",\r\n")
            .unwrap();
        assert_eq!(records.len(), 3);
        assert_eq!(records[0], vec!["a", "b"]);
        assert_eq!(records[1], vec!["x,y", "q\"z"]);
        assert_eq!(records[2], vec!["line\nbreak", ""]);

        let records = parse_csv("a,b,").unwrap();
        assert_eq!(records, vec![vec!["a", "b", ""]]);
        let records = parse_csv("\u{feff}a,b\n1,2").unwrap();
        assert_eq!(records, vec![vec!["a", "b"], vec!["1", "2"]]);
    }

    #[test]
    fn csv_parser_rejects_malformed_documents_and_bounds() {
        assert_eq!(parse_csv("\"open"), Err(Error::InvalidInput));
        assert_eq!(parse_csv("a\"b"), Err(Error::InvalidInput));
        assert_eq!(parse_csv("\"a\"b"), Err(Error::InvalidInput));
        let too_wide = std::iter::repeat_n("x", MAX_TRANSFER_COLUMNS + 1)
            .collect::<Vec<_>>()
            .join(",");
        assert_eq!(
            parse_csv(&too_wide),
            Err(Error::ResourceExhausted)
        );
        let too_large = format!("\"{}\"", "x".repeat(MAX_CELL_BYTES + 1));
        assert_eq!(parse_csv(&too_large), Err(Error::ResourceExhausted));
    }

    #[tokio::test]
    async fn csv_export_quotes_guards_formulas_and_stops_at_limits() {
        let rows = row_set(
            vec![
                Column::new("id", None).unwrap(),
                Column::new("name", None).unwrap(),
            ],
            vec![
                row(vec![Value::Integer(1), Value::Text("a,b".to_owned())]),
                row(vec![Value::Null, Value::Text("=formula".to_owned())]),
            ],
        );
        let options = CsvExportOptions::default();
        let mut output = Vec::new();
        let summary = export_csv(rows, &options, |chunk| {
            output.extend_from_slice(chunk);
            Ok(())
        })
        .await
        .unwrap();
        assert_eq!(summary.rows(), 2);
        assert!(!summary.is_truncated());
        assert_eq!(
            String::from_utf8(output).unwrap(),
            "id,name\n1,\"a,b\"\n\\N,'=formula\n"
        );

        let rows = row_set(
            vec![Column::new("id", None).unwrap()],
            vec![
                row(vec![Value::Integer(1)]),
                row(vec![Value::Integer(2)]),
            ],
        );
        let options = CsvExportOptions {
            max_rows: Some(1),
            ..CsvExportOptions::default()
        };
        let mut output = Vec::new();
        let summary = export_csv(rows, &options, |chunk| {
            output.extend_from_slice(chunk);
            Ok(())
        })
        .await
        .unwrap();
        assert_eq!(summary.rows(), 1);
        assert!(summary.is_truncated());
        assert_eq!(String::from_utf8(output).unwrap(), "id\n1\n");
    }

    #[tokio::test]
    async fn json_export_preserves_columns_and_values() {
        let rows = row_set(
            vec![
                Column::new("id", None).unwrap(),
                Column::new("name", None).unwrap(),
            ],
            vec![
                row(vec![Value::Integer(1), Value::Text("alpha".to_owned())]),
                row(vec![Value::Null, Value::Bytes(vec![1, 2, 3])]),
            ],
        );
        let mut output = Vec::new();
        let summary = export_json(rows, &JsonExportOptions::default(), |chunk| {
            output.extend_from_slice(chunk);
            Ok(())
        })
        .await
        .unwrap();
        assert_eq!(summary.rows(), 2);
        let document: JsonValue = serde_json::from_slice(&output).unwrap();
        assert_eq!(document["columns"], serde_json::json!(["id", "name"]));
        assert_eq!(document["rows"][0], serde_json::json!([1, "alpha"]));
        assert_eq!(document["rows"][1], serde_json::json!([null, "AQID"]));
    }

    #[test]
    fn csv_options_default_to_a_safe_round_trip() {
        assert!(CsvExportOptions::default().include_header);
        assert!(CsvExportOptions::default().formula_guard);
        assert_eq!(CsvExportOptions::default().null_text, "\\N");
        assert!(CsvImportOptions::default().has_header);
        assert_eq!(CsvImportOptions::default().batch_rows, 128);
        assert_eq!(
            CsvImportOptions::default().null_text.as_deref(),
            Some("\\N")
        );
    }

    #[test]
    fn csv_fields_quote_and_guard_without_changing_ordinary_text() {
        let mut output = String::new();
        write_csv_field("plain", true, &mut output);
        assert_eq!(output, "plain");
        output.clear();
        write_csv_field("=cmd", true, &mut output);
        assert_eq!(output, "'=cmd");
        output.clear();
        write_csv_field("a\"b", true, &mut output);
        assert_eq!(output, "\"a\"\"b\"");
        output.clear();
        write_csv_field(" leading", true, &mut output);
        assert_eq!(output, "\" leading\"");
        output.clear();
        write_csv_field("=cmd", false, &mut output);
        assert_eq!(output, "=cmd");
    }
}
