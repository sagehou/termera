// SPDX-License-Identifier: GPL-3.0-only

//! Safe, parameterized row mutations with optimistic concurrency.
//!
//! A row is editable only when the caller supplies stable key values. Update
//! and delete statements also accept an optional version column; a stale
//! version makes the statement affect zero rows, and the service returns
//! `source_changed` instead of guessing. Every mutation runs in a typed
//! transaction and commits only after exactly one row was affected.

use std::{collections::BTreeSet, fmt};

use termera_domain::{Error, RequestContext};

use super::{
    sql::{
        SqlTable, is_sql_engine, placeholder, placeholders, quote_identifier, validate_identifier,
    },
    transaction::{Transaction, rollback_after_error},
};
use crate::{
    DatabaseCapabilities, DatabaseConnection, DatabaseEngine, MAX_COLUMNS, Parameters, Query,
    QueryControl, QueryResult, Row, UpdateResult, Value,
};

/// The operation represented by one staged mutation.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
#[non_exhaustive]
pub enum RowOperation {
    Insert,
    Update,
    Delete,
}

impl RowOperation {
    pub const fn name(self) -> &'static str {
        match self {
            Self::Insert => "insert",
            Self::Update => "update",
            Self::Delete => "delete",
        }
    }
}

/// What the workbench shows before applying a mutation. It names the exact
/// engine, table, operation, and expected row count, but never contains values.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct RowMutationPreview {
    operation: RowOperation,
    engine: DatabaseEngine,
    table: String,
    expected_rows: u64,
    requires_confirmation: bool,
}

impl RowMutationPreview {
    pub const fn operation(&self) -> RowOperation {
        self.operation
    }

    pub const fn engine(&self) -> DatabaseEngine {
        self.engine
    }

    pub fn table(&self) -> &str {
        &self.table
    }

    pub const fn expected_rows(&self) -> u64 {
        self.expected_rows
    }

    /// Inserts are additive; updates and deletes require explicit confirmation.
    pub const fn requires_confirmation(&self) -> bool {
        self.requires_confirmation
    }
}

/// The committed effect of one mutation.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct RowMutationOutcome {
    affected_rows: u64,
    last_insert_rowid: Option<i64>,
    preview: RowMutationPreview,
}

impl RowMutationOutcome {
    pub const fn affected_rows(&self) -> u64 {
        self.affected_rows
    }

    pub const fn last_insert_rowid(&self) -> Option<i64> {
        self.last_insert_rowid
    }

    pub const fn preview(&self) -> &RowMutationPreview {
        &self.preview
    }
}

/// An insert plan. Column order is preserved.
#[derive(Clone, PartialEq)]
pub struct RowInsert {
    table: SqlTable,
    values: Vec<(String, Value)>,
}

impl RowInsert {
    pub fn new(
        table: SqlTable,
        values: impl IntoIterator<Item = (String, Value)>,
    ) -> Result<Self, Error> {
        let values = values.into_iter().collect::<Vec<_>>();
        validate_named_values(&values)?;
        Ok(Self { table, values })
    }

    pub fn table(&self) -> &SqlTable {
        &self.table
    }

    pub fn values(&self) -> &[(String, Value)] {
        &self.values
    }
}

impl fmt::Debug for RowInsert {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter
            .debug_struct("RowInsert")
            .field("table", &self.table)
            .field("values", &self.values.len())
            .finish()
    }
}

/// An update plan with stable keys and an optional optimistic version check.
#[derive(Clone, PartialEq)]
pub struct RowUpdate {
    table: SqlTable,
    keys: Vec<(String, Value)>,
    version: Option<(String, Value)>,
    changes: Vec<(String, Value)>,
}

impl RowUpdate {
    pub fn new(
        table: SqlTable,
        keys: impl IntoIterator<Item = (String, Value)>,
        changes: impl IntoIterator<Item = (String, Value)>,
    ) -> Result<Self, Error> {
        let keys = keys.into_iter().collect::<Vec<_>>();
        let changes = changes.into_iter().collect::<Vec<_>>();
        validate_keys(&keys)?;
        validate_named_values(&changes)?;
        if keys
            .iter()
            .any(|(key, _)| changes.iter().any(|(change, _)| change == key))
        {
            return Err(Error::InvalidInput);
        }
        Ok(Self {
            table,
            keys,
            version: None,
            changes,
        })
    }

    pub fn with_version(
        mut self,
        column: impl Into<String>,
        value: Value,
    ) -> Result<Self, Error> {
        let column = column.into();
        validate_version(&column, &value, &self.keys, &self.changes)?;
        self.version = Some((column, value));
        Ok(self)
    }

    pub fn table(&self) -> &SqlTable {
        &self.table
    }

    pub fn keys(&self) -> &[(String, Value)] {
        &self.keys
    }

    pub fn version(&self) -> Option<&(String, Value)> {
        self.version.as_ref()
    }

    pub fn changes(&self) -> &[(String, Value)] {
        &self.changes
    }
}

impl fmt::Debug for RowUpdate {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter
            .debug_struct("RowUpdate")
            .field("table", &self.table)
            .field("keys", &self.keys.len())
            .field("version", &self.version.is_some())
            .field("changes", &self.changes.len())
            .finish()
    }
}

/// A delete plan with stable keys and an optional optimistic version check.
#[derive(Clone, PartialEq)]
pub struct RowDelete {
    table: SqlTable,
    keys: Vec<(String, Value)>,
    version: Option<(String, Value)>,
}

impl RowDelete {
    pub fn new(
        table: SqlTable,
        keys: impl IntoIterator<Item = (String, Value)>,
    ) -> Result<Self, Error> {
        let keys = keys.into_iter().collect::<Vec<_>>();
        validate_keys(&keys)?;
        Ok(Self {
            table,
            keys,
            version: None,
        })
    }

    pub fn with_version(
        mut self,
        column: impl Into<String>,
        value: Value,
    ) -> Result<Self, Error> {
        let column = column.into();
        validate_version(&column, &value, &self.keys, &[])?;
        self.version = Some((column, value));
        Ok(self)
    }

    pub fn table(&self) -> &SqlTable {
        &self.table
    }

    pub fn keys(&self) -> &[(String, Value)] {
        &self.keys
    }

    pub fn version(&self) -> Option<&(String, Value)> {
        self.version.as_ref()
    }
}

impl fmt::Debug for RowDelete {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter
            .debug_struct("RowDelete")
            .field("table", &self.table)
            .field("keys", &self.keys.len())
            .field("version", &self.version.is_some())
            .finish()
    }
}

/// One staged insert, update, or delete.
#[derive(Clone, PartialEq)]
pub enum RowMutation {
    Insert(RowInsert),
    Update(RowUpdate),
    Delete(RowDelete),
}

impl RowMutation {
    pub const fn operation(&self) -> RowOperation {
        match self {
            Self::Insert(_) => RowOperation::Insert,
            Self::Update(_) => RowOperation::Update,
            Self::Delete(_) => RowOperation::Delete,
        }
    }

    pub fn table(&self) -> &SqlTable {
        match self {
            Self::Insert(insert) => insert.table(),
            Self::Update(update) => update.table(),
            Self::Delete(delete) => delete.table(),
        }
    }

    pub fn preview(&self, engine: DatabaseEngine) -> Result<RowMutationPreview, Error> {
        if !is_sql_engine(engine) {
            return Err(Error::Unsupported);
        }
        Ok(RowMutationPreview {
            operation: self.operation(),
            engine,
            table: self.table().render(engine)?,
            expected_rows: 1,
            requires_confirmation: self.operation() != RowOperation::Insert,
        })
    }

    /// Apply the mutation in one transaction. Zero affected rows means the row
    /// changed or disappeared and is reported as `source_changed`; any failure
    /// rolls the transaction back before returning.
    pub async fn apply(
        &self,
        connection: &dyn DatabaseConnection,
        engine: DatabaseEngine,
        read_only: bool,
        request: RequestContext<'_>,
        control: &QueryControl,
    ) -> Result<RowMutationOutcome, Error> {
        if read_only {
            return Err(Error::PermissionDenied);
        }
        let preview = self.preview(engine)?;
        if connection.engine() != engine {
            return Err(Error::InvalidInput);
        }
        if !connection
            .capabilities()
            .contains(DatabaseCapabilities::TRANSACTIONS)
        {
            return Err(Error::Unsupported);
        }
        let (sql, parameters) = self.statement(engine)?;
        let query = Query::new(sql, parameters)?;
        let transaction = Transaction::begin(connection, request, control).await?;
        let result = match transaction.execute(request, control, query).await {
            Ok(result) => result,
            Err(error) => {
                return Err(rollback_after_error(transaction, request, control, error).await);
            }
        };
        let update = match result {
            QueryResult::Affected(update) => update,
            QueryResult::Rows(mut rows) => {
                let mut affected_rows = 0_u64;
                loop {
                    match rows.next_page().await {
                        Ok(Some(page)) => {
                            affected_rows = affected_rows.saturating_add(page.len() as u64);
                        }
                        Ok(None) => break,
                        Err(error) => {
                            return Err(
                                rollback_after_error(transaction, request, control, error).await
                            );
                        }
                    }
                }
                UpdateResult::new(affected_rows, None)
            }
        };
        if update.rows_affected() != preview.expected_rows() {
            if transaction.rollback(request, control).await.is_err() {
                return Err(Error::OutcomeUnknown);
            }
            return Err(Error::SourceChanged);
        }
        transaction.commit(request, control).await?;
        Ok(RowMutationOutcome {
            affected_rows: update.rows_affected(),
            last_insert_rowid: update.last_insert_rowid(),
            preview,
        })
    }

    fn statement(&self, engine: DatabaseEngine) -> Result<(String, Parameters), Error> {
        let table = self.table().render(engine)?;
        match self {
            Self::Insert(insert) => {
                let columns = insert
                    .values
                    .iter()
                    .map(|(name, _)| quote_identifier(engine, name))
                    .collect::<Result<Vec<_>, _>>()?
                    .join(", ");
                let values = insert
                    .values
                    .iter()
                    .map(|(_, value)| value.clone())
                    .collect::<Vec<_>>();
                let sql = format!(
                    "INSERT INTO {table} ({columns}) VALUES ({})",
                    placeholders(engine, values.len())
                );
                Ok((sql, Parameters::positional(values)?))
            }
            Self::Update(update) => {
                let mut index = 1_usize;
                let mut assignments = Vec::with_capacity(update.changes.len());
                let mut values = Vec::with_capacity(
                    update.changes.len()
                        + update.keys.len()
                        + if update.version.is_some() { 1 } else { 0 },
                );
                for (column, value) in &update.changes {
                    assignments.push(format!(
                        "{} = {}",
                        quote_identifier(engine, column)?,
                        placeholder(engine, index)
                    ));
                    index += 1;
                    values.push(value.clone());
                }
                let mut conditions = Vec::with_capacity(update.keys.len() + 1);
                for (column, value) in &update.keys {
                    conditions.push(format!(
                        "{} = {}",
                        quote_identifier(engine, column)?,
                        placeholder(engine, index)
                    ));
                    index += 1;
                    values.push(value.clone());
                }
                if let Some((column, value)) = &update.version {
                    conditions.push(format!(
                        "{} = {}",
                        quote_identifier(engine, column)?,
                        placeholder(engine, index)
                    ));
                    values.push(value.clone());
                }
                debug_assert!(!assignments.is_empty());
                debug_assert!(!conditions.is_empty());
                let sql = format!(
                    "UPDATE {table} SET {} WHERE {}",
                    assignments.join(", "),
                    conditions.join(" AND ")
                );
                Ok((sql, Parameters::positional(values)?))
            }
            Self::Delete(delete) => {
                let mut index = 1_usize;
                let mut conditions = Vec::with_capacity(delete.keys.len() + 1);
                let mut values = Vec::with_capacity(
                    delete.keys.len() + if delete.version.is_some() { 1 } else { 0 },
                );
                for (column, value) in &delete.keys {
                    conditions.push(format!(
                        "{} = {}",
                        quote_identifier(engine, column)?,
                        placeholder(engine, index)
                    ));
                    index += 1;
                    values.push(value.clone());
                }
                if let Some((column, value)) = &delete.version {
                    conditions.push(format!(
                        "{} = {}",
                        quote_identifier(engine, column)?,
                        placeholder(engine, index)
                    ));
                    values.push(value.clone());
                }
                debug_assert!(!conditions.is_empty());
                let sql = format!("DELETE FROM {table} WHERE {}", conditions.join(" AND "));
                Ok((sql, Parameters::positional(values)?))
            }
        }
    }
}

impl fmt::Debug for RowMutation {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter
            .debug_struct("RowMutation")
            .field("operation", &self.operation())
            .field("table", self.table())
            .finish()
    }
}

fn validate_named_values(values: &[(String, Value)]) -> Result<(), Error> {
    if values.is_empty() || values.len() > MAX_COLUMNS {
        return Err(Error::InvalidInput);
    }
    let mut names = BTreeSet::new();
    for (name, _) in values {
        validate_identifier(name)?;
        if !names.insert(name.as_str()) {
            return Err(Error::InvalidInput);
        }
    }
    Row::new(values.iter().map(|(_, value)| value.clone()).collect())?;
    Ok(())
}

fn validate_keys(keys: &[(String, Value)]) -> Result<(), Error> {
    validate_named_values(keys)?;
    if keys.iter().any(|(_, value)| value.is_null()) {
        return Err(Error::InvalidInput);
    }
    Ok(())
}

fn validate_version(
    column: &str,
    value: &Value,
    keys: &[(String, Value)],
    changes: &[(String, Value)],
) -> Result<(), Error> {
    validate_identifier(column)?;
    if value.is_null()
        || keys.iter().any(|(key, _)| key == column)
        || changes.iter().any(|(change, _)| change == column)
    {
        return Err(Error::InvalidInput);
    }
    Row::new(vec![value.clone()])?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn table() -> SqlTable {
        SqlTable::new("items").unwrap()
    }

    fn values() -> Vec<(String, Value)> {
        vec![
            ("id".to_owned(), Value::Integer(1)),
            ("name".to_owned(), Value::Text("alpha".to_owned())),
        ]
    }

    #[test]
    fn row_plans_reject_missing_keys_duplicates_and_key_updates() {
        assert_eq!(
            RowUpdate::new(table(), Vec::new(), values()),
            Err(Error::InvalidInput)
        );
        assert_eq!(
            RowUpdate::new(
                table(),
                vec![("id".to_owned(), Value::Null)],
                values()
            ),
            Err(Error::InvalidInput)
        );
        assert_eq!(
            RowUpdate::new(
                table(),
                vec![("id".to_owned(), Value::Integer(1))],
                vec![("id".to_owned(), Value::Integer(2))]
            ),
            Err(Error::InvalidInput)
        );
        assert_eq!(
            RowDelete::new(table(), vec![("id".to_owned(), Value::Integer(1))])
                .unwrap()
                .with_version("id", Value::Integer(1)),
            Err(Error::InvalidInput)
        );
        assert_eq!(
            RowUpdate::new(
                table(),
                vec![("id".to_owned(), Value::Integer(1))],
                vec![("name".to_owned(), Value::Text("next".to_owned()))]
            )
            .unwrap()
            .with_version("version", Value::Null),
            Err(Error::InvalidInput)
        );
        assert_eq!(
            RowInsert::new(
                table(),
                vec![
                    ("id".to_owned(), Value::Integer(1)),
                    ("id".to_owned(), Value::Integer(2))
                ]
            ),
            Err(Error::InvalidInput)
        );
    }

    #[test]
    fn row_plans_render_engine_specific_statements_without_values() {
        let insert = RowMutation::Insert(RowInsert::new(table(), values()).unwrap());
        let (sql, parameters) = insert.statement(DatabaseEngine::PostgreSql).unwrap();
        assert_eq!(
            sql,
            "INSERT INTO \"items\" (\"id\", \"name\") VALUES ($1, $2)"
        );
        assert_eq!(parameters.len(), 2);
        assert!(!format!("{insert:?}").contains("alpha"));
        assert!(!format!("{parameters:?}").contains("alpha"));

        let update = RowMutation::Update(
            RowUpdate::new(
                table(),
                vec![("id".to_owned(), Value::Integer(1))],
                vec![("name".to_owned(), Value::Text("beta".to_owned()))],
            )
            .unwrap()
            .with_version("version", Value::Integer(7))
            .unwrap(),
        );
        let (sql, parameters) = update.statement(DatabaseEngine::MySql).unwrap();
        assert_eq!(
            sql,
            "UPDATE `items` SET `name` = ? WHERE `id` = ? AND `version` = ?"
        );
        assert_eq!(parameters.len(), 3);

        let delete = RowMutation::Delete(
            RowDelete::new(table(), vec![("id".to_owned(), Value::Integer(1))])
                .unwrap()
                .with_version("version", Value::Integer(7))
                .unwrap(),
        );
        let (sql, _) = delete.statement(DatabaseEngine::Sqlite).unwrap();
        assert_eq!(
            sql,
            "DELETE FROM \"items\" WHERE \"id\" = ? AND \"version\" = ?"
        );

        let preview = delete.preview(DatabaseEngine::Sqlite).unwrap();
        assert_eq!(preview.operation(), RowOperation::Delete);
        assert!(preview.requires_confirmation());
        assert_eq!(preview.expected_rows(), 1);
        assert_eq!(preview.table(), "\"items\"");
        assert_eq!(
            insert.preview(DatabaseEngine::Redis),
            Err(Error::Unsupported)
        );
    }
}
