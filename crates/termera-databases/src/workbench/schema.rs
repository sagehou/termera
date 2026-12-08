// SPDX-License-Identifier: GPL-3.0-only

//! Lazy schema navigation for the workbench.
//!
//! A [`SchemaNavigator`] lists one level at a time: roots, children of a
//! database or schema, then columns and indexes of a table. Every response is
//! capped by [`MAX_SCHEMA_NODES`]; a capped response sets `truncated`, so the
//! workbench can ask the user to narrow the scope instead of materializing an
//! unbounded catalog.

use std::fmt;

use base64::Engine as _;
use serde_json::Value as JsonValue;
use termera_domain::{Error, RequestContext};

use super::sql::{quote_identifier, validate_identifier};
use crate::{
    DatabaseConnection, DatabaseEngine, Parameters, Query, QueryControl, QueryResult, Row, Value,
};

/// Maximum nodes returned by one schema listing.
pub const MAX_SCHEMA_NODES: usize = 512;

/// Maximum navigation depth. Database, schema, table and column/index levels
/// are the supported shape of the workbench tree.
pub const MAX_SCHEMA_DEPTH: usize = 4;

const MAX_SCHEMA_DETAIL_BYTES: usize = 256;
const SCHEMA_QUERY_LIMIT: usize = MAX_SCHEMA_NODES + 1;

/// The kind of one workbench schema node.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
#[non_exhaustive]
pub enum SchemaNodeKind {
    Database,
    Schema,
    Table,
    View,
    Column,
    Index,
    Key,
    Collection,
}

/// One schema-tree entry. `has_children` tells the UI whether expanding the
/// node requires another listing call.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct SchemaNode {
    kind: SchemaNodeKind,
    name: String,
    detail: Option<String>,
    has_children: bool,
}

impl SchemaNode {
    pub fn new(
        kind: SchemaNodeKind,
        name: impl Into<String>,
        detail: Option<String>,
        has_children: bool,
    ) -> Result<Self, Error> {
        let name = name.into();
        validate_identifier(&name)?;
        Ok(Self {
            kind,
            name,
            detail: normalize_detail(detail),
            has_children,
        })
    }

    pub const fn kind(&self) -> SchemaNodeKind {
        self.kind
    }

    pub fn name(&self) -> &str {
        &self.name
    }

    pub fn detail(&self) -> Option<&str> {
        self.detail.as_deref()
    }

    pub const fn has_children(&self) -> bool {
        self.has_children
    }
}

/// One segment of a schema path. Kind is retained so the navigator can reject
/// a path that does not match the engine's hierarchy.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct SchemaSegment {
    kind: SchemaNodeKind,
    name: String,
}

impl SchemaSegment {
    pub const fn kind(&self) -> SchemaNodeKind {
        self.kind
    }

    pub fn name(&self) -> &str {
        &self.name
    }
}

/// A path from the root to one schema node.
#[derive(Clone, Debug, Default, Eq, PartialEq)]
pub struct SchemaPath {
    segments: Vec<SchemaSegment>,
}

impl SchemaPath {
    pub const fn root() -> Self {
        Self {
            segments: Vec::new(),
        }
    }

    pub fn push(&self, kind: SchemaNodeKind, name: impl Into<String>) -> Result<Self, Error> {
        if self.segments.len() >= MAX_SCHEMA_DEPTH {
            return Err(Error::InvalidInput);
        }
        let name = name.into();
        validate_identifier(&name)?;
        let mut segments = self.segments.clone();
        segments.push(SchemaSegment { kind, name });
        Ok(Self { segments })
    }

    pub fn segments(&self) -> &[SchemaSegment] {
        &self.segments
    }

    pub fn depth(&self) -> usize {
        self.segments.len()
    }

    pub fn is_root(&self) -> bool {
        self.segments.is_empty()
    }

    pub fn last(&self) -> Option<&SchemaSegment> {
        self.segments.last()
    }
}

/// One bounded level of the schema tree.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct SchemaListing {
    nodes: Vec<SchemaNode>,
    truncated: bool,
}

impl SchemaListing {
    pub fn new(nodes: Vec<SchemaNode>, truncated: bool) -> Result<Self, Error> {
        if nodes.len() > MAX_SCHEMA_NODES {
            return Err(Error::ResourceExhausted);
        }
        Ok(Self { nodes, truncated })
    }

    pub fn nodes(&self) -> &[SchemaNode] {
        &self.nodes
    }

    pub fn into_nodes(self) -> Vec<SchemaNode> {
        self.nodes
    }

    pub const fn is_truncated(&self) -> bool {
        self.truncated
    }

    pub fn len(&self) -> usize {
        self.nodes.len()
    }

    pub fn is_empty(&self) -> bool {
        self.nodes.is_empty()
    }
}

/// Navigation preferences. System catalogs are hidden by default because they
/// are large and rarely edited.
#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
pub struct SchemaOptions {
    include_system: bool,
}

impl SchemaOptions {
    /// Include engine and vendor system catalogs in listings.
    pub const fn with_system_objects(include_system: bool) -> Self {
        Self { include_system }
    }

    pub const fn include_system(self) -> bool {
        self.include_system
    }
}

/// One lazy schema listing service over a live connection.
pub struct SchemaNavigator<'a> {
    connection: &'a dyn DatabaseConnection,
    engine: DatabaseEngine,
    options: SchemaOptions,
}

impl<'a> SchemaNavigator<'a> {
    pub fn new(
        connection: &'a dyn DatabaseConnection,
        engine: DatabaseEngine,
    ) -> Result<Self, Error> {
        if connection.engine() != engine {
            return Err(Error::InvalidInput);
        }
        Ok(Self {
            connection,
            engine,
            options: SchemaOptions::default(),
        })
    }

    pub const fn with_options(mut self, options: SchemaOptions) -> Self {
        self.options = options;
        self
    }

    pub async fn list(
        &self,
        request: RequestContext<'_>,
        control: &QueryControl,
        path: &SchemaPath,
    ) -> Result<SchemaListing, Error> {
        request.check()?;
        if control.is_cancelled() {
            return Err(Error::Cancelled);
        }
        if path.depth() > MAX_SCHEMA_DEPTH {
            return Err(Error::InvalidInput);
        }
        match self.engine {
            DatabaseEngine::Sqlite => self.list_sqlite(request, control, path).await,
            DatabaseEngine::PostgreSql | DatabaseEngine::CockroachDb => {
                self.list_postgres(request, control, path).await
            }
            DatabaseEngine::MySql | DatabaseEngine::MariaDb | DatabaseEngine::TiDb => {
                self.list_mysql(request, control, path).await
            }
            DatabaseEngine::Rqlite => self.list_rqlite(request, control, path).await,
            DatabaseEngine::Redis => self.list_redis(request, control, path).await,
            DatabaseEngine::MongoDb => self.list_mongo(request, control, path).await,
            DatabaseEngine::Elasticsearch => self.list_elasticsearch(request, control, path).await,
            _ => Err(Error::Unsupported),
        }
    }

    async fn fetch_rows(
        &self,
        request: RequestContext<'_>,
        control: &QueryControl,
        sql: &str,
        parameters: Parameters,
    ) -> Result<(Vec<Row>, bool), Error> {
        request.check()?;
        let query = Query::new(sql, parameters)?;
        let result = self.connection.execute(request, query, control).await?;
        let QueryResult::Rows(mut rows) = result else {
            return Err(Error::Internal);
        };
        let mut collected = Vec::new();
        let mut truncated = false;
        loop {
            request.check()?;
            let page = rows.next_page().await?;
            let Some(page) = page else {
                break;
            };
            let done = page.is_done();
            for row in page.into_rows() {
                if collected.len() >= MAX_SCHEMA_NODES {
                    truncated = true;
                    break;
                }
                collected.push(row);
            }
            if truncated || done {
                break;
            }
        }
        Ok((collected, truncated))
    }

    async fn list_sqlite(
        &self,
        request: RequestContext<'_>,
        control: &QueryControl,
        path: &SchemaPath,
    ) -> Result<SchemaListing, Error> {
        match path.depth() {
            0 => {
                let (rows, mut truncated) = self
                    .fetch_rows(request, control, "PRAGMA database_list", Parameters::None)
                    .await?;
                let mut nodes = Vec::new();
                for row in rows {
                    let name = text(&row, 1)?;
                    let file = optional_text(&row, 2)?.unwrap_or_default();
                    let detail = if file.is_empty() {
                        Some(if name == "temp" {
                            "temporary".to_owned()
                        } else {
                            "memory".to_owned()
                        })
                    } else {
                        Some(file)
                    };
                    let node = SchemaNode::new(SchemaNodeKind::Database, name, detail, true)?;
                    if !push_node(&mut nodes, node) {
                        truncated = true;
                        break;
                    }
                }
                SchemaListing::new(nodes, truncated)
            }
            1 => {
                let database = require_kind(path, 0, &[SchemaNodeKind::Database])?;
                self.list_sqlite_objects(request, control, Some(database))
                    .await
            }
            2 => {
                let database = require_kind(path, 0, &[SchemaNodeKind::Database])?;
                let table = require_kind(
                    path,
                    1,
                    &[SchemaNodeKind::Table, SchemaNodeKind::View],
                )?;
                self.list_sqlite_columns(request, control, Some(database), table)
                    .await
            }
            _ => Err(Error::InvalidInput),
        }
    }

    async fn list_sqlite_objects(
        &self,
        request: RequestContext<'_>,
        control: &QueryControl,
        database: Option<&str>,
    ) -> Result<SchemaListing, Error> {
        let prefix = sqlite_schema_prefix(database)?;
        let sql = format!(
            "SELECT name, type FROM {prefix}sqlite_schema \
             WHERE type IN ('table', 'view') AND name NOT LIKE 'sqlite_%' \
             ORDER BY name LIMIT {SCHEMA_QUERY_LIMIT}"
        );
        let (rows, mut truncated) = self
            .fetch_rows(request, control, &sql, Parameters::None)
            .await?;
        let mut nodes = Vec::new();
        for row in rows {
            let name = text(&row, 0)?;
            let kind = match text(&row, 1)?.as_str() {
                "view" => SchemaNodeKind::View,
                _ => SchemaNodeKind::Table,
            };
            let detail = match kind {
                SchemaNodeKind::View => Some("view".to_owned()),
                _ => Some("table".to_owned()),
            };
            let node = SchemaNode::new(kind, name, detail, true)?;
            if !push_node(&mut nodes, node) {
                truncated = true;
                break;
            }
        }
        SchemaListing::new(nodes, truncated)
    }

    async fn list_sqlite_columns(
        &self,
        request: RequestContext<'_>,
        control: &QueryControl,
        database: Option<&str>,
        table: &str,
    ) -> Result<SchemaListing, Error> {
        let prefix = sqlite_schema_prefix(database)?;
        let quoted_table = quote_identifier(DatabaseEngine::Sqlite, table)?;
        let columns_sql = format!("PRAGMA {prefix}table_xinfo({quoted_table})");
        let indexes_sql = format!("PRAGMA {prefix}index_list({quoted_table})");
        let (column_rows, column_truncated) = self
            .fetch_rows(request, control, &columns_sql, Parameters::None)
            .await?;
        let (index_rows, index_truncated) = self
            .fetch_rows(request, control, &indexes_sql, Parameters::None)
            .await?;
        let mut nodes = Vec::new();
        let mut truncated = false;
        for row in column_rows {
            let name = text(&row, 1)?;
            let mut detail = Vec::new();
            if let Some(declared) = optional_text(&row, 2)? {
                if !declared.is_empty() {
                    detail.push(declared);
                }
            }
            if integer(&row, 3)? != 0 {
                detail.push("not null".to_owned());
            }
            if integer(&row, 5)? != 0 {
                detail.push("primary key".to_owned());
            }
            if integer(&row, 6)? != 0 {
                detail.push("hidden".to_owned());
            }
            let node = SchemaNode::new(
                SchemaNodeKind::Column,
                name,
                join_detail(detail),
                false,
            )?;
            if !push_node(&mut nodes, node) {
                truncated = true;
                break;
            }
        }
        if !truncated {
            for row in index_rows {
                let name = text(&row, 1)?;
                let mut detail = Vec::new();
                if integer(&row, 2)? != 0 {
                    detail.push("unique".to_owned());
                }
                if let Some(origin) = optional_text(&row, 3)? {
                    match origin.as_str() {
                        "pk" => detail.push("primary key".to_owned()),
                        "u" => detail.push("unique".to_owned()),
                        _ => {}
                    }
                }
                if integer(&row, 4)? != 0 {
                    detail.push("partial".to_owned());
                }
                let node = SchemaNode::new(
                    SchemaNodeKind::Index,
                    name,
                    join_detail(detail),
                    false,
                )?;
                if !push_node(&mut nodes, node) {
                    truncated = true;
                    break;
                }
            }
        }
        truncated = truncated || column_truncated || index_truncated;
        SchemaListing::new(nodes, truncated)
    }

    async fn list_postgres(
        &self,
        request: RequestContext<'_>,
        control: &QueryControl,
        path: &SchemaPath,
    ) -> Result<SchemaListing, Error> {
        match path.depth() {
            0 => {
                let filter = if self.options.include_system {
                    ""
                } else {
                    "WHERE schema_name NOT LIKE 'pg_%' \
                     AND schema_name <> 'information_schema' \
                     AND schema_name <> 'crdb_internal'"
                };
                let sql = format!(
                    "SELECT schema_name FROM information_schema.schemata {filter} \
                     ORDER BY schema_name LIMIT {SCHEMA_QUERY_LIMIT}"
                );
                let (rows, mut truncated) = self
                    .fetch_rows(request, control, &sql, Parameters::None)
                    .await?;
                let mut nodes = Vec::new();
                for row in rows {
                    let node = SchemaNode::new(
                        SchemaNodeKind::Schema,
                        text(&row, 0)?,
                        Some("schema".to_owned()),
                        true,
                    )?;
                    if !push_node(&mut nodes, node) {
                        truncated = true;
                        break;
                    }
                }
                SchemaListing::new(nodes, truncated)
            }
            1 => {
                let schema = require_kind(path, 0, &[SchemaNodeKind::Schema])?;
                let sql = format!(
                    "SELECT table_name, table_type FROM information_schema.tables \
                     WHERE table_schema = $1 ORDER BY table_name LIMIT {SCHEMA_QUERY_LIMIT}"
                );
                let parameters = Parameters::positional(vec![Value::Text(schema.to_owned())])?;
                let (rows, mut truncated) = self
                    .fetch_rows(request, control, &sql, parameters)
                    .await?;
                let mut nodes = Vec::new();
                for row in rows {
                    let kind = if text(&row, 1)?.ends_with("VIEW") {
                        SchemaNodeKind::View
                    } else {
                        SchemaNodeKind::Table
                    };
                    let node = SchemaNode::new(
                        kind,
                        text(&row, 0)?,
                        Some(if kind == SchemaNodeKind::View {
                            "view".to_owned()
                        } else {
                            "table".to_owned()
                        }),
                        true,
                    )?;
                    if !push_node(&mut nodes, node) {
                        truncated = true;
                        break;
                    }
                }
                SchemaListing::new(nodes, truncated)
            }
            2 => {
                let schema = require_kind(path, 0, &[SchemaNodeKind::Schema])?;
                let table = require_kind(
                    path,
                    1,
                    &[SchemaNodeKind::Table, SchemaNodeKind::View],
                )?;
                self.list_postgres_columns(request, control, schema, table)
                    .await
            }
            _ => Err(Error::InvalidInput),
        }
    }

    async fn list_postgres_columns(
        &self,
        request: RequestContext<'_>,
        control: &QueryControl,
        schema: &str,
        table: &str,
    ) -> Result<SchemaListing, Error> {
        let columns_sql = format!(
            "SELECT c.column_name, c.data_type, c.is_nullable, \
                    EXISTS ( \
                        SELECT 1 FROM information_schema.table_constraints tc \
                        JOIN information_schema.key_column_usage kcu \
                          ON tc.constraint_name = kcu.constraint_name \
                         AND tc.table_schema = kcu.table_schema \
                         AND tc.table_name = kcu.table_name \
                        WHERE tc.constraint_type = 'PRIMARY KEY' \
                          AND tc.table_schema = c.table_schema \
                          AND tc.table_name = c.table_name \
                          AND kcu.column_name = c.column_name \
                    ) \
             FROM information_schema.columns c \
             WHERE c.table_schema = $1 AND c.table_name = $2 \
             ORDER BY c.ordinal_position LIMIT {SCHEMA_QUERY_LIMIT}"
        );
        let parameters = Parameters::positional(vec![
            Value::Text(schema.to_owned()),
            Value::Text(table.to_owned()),
        ])?;
        let (column_rows, column_truncated) = self
            .fetch_rows(request, control, &columns_sql, parameters)
            .await?;
        let indexes_sql = format!(
            "SELECT indexname, indexdef FROM pg_indexes \
             WHERE schemaname = $1 AND tablename = $2 \
             ORDER BY indexname LIMIT {SCHEMA_QUERY_LIMIT}"
        );
        let parameters = Parameters::positional(vec![
            Value::Text(schema.to_owned()),
            Value::Text(table.to_owned()),
        ])?;
        let (index_rows, index_truncated) = self
            .fetch_rows(request, control, &indexes_sql, parameters)
            .await?;
        let mut nodes = Vec::new();
        let mut truncated = false;
        for row in column_rows {
            let mut detail = Vec::new();
            if let Some(data_type) = optional_text(&row, 1)? {
                if !data_type.is_empty() {
                    detail.push(data_type);
                }
            }
            if optional_text(&row, 2)?.as_deref() == Some("NO") {
                detail.push("not null".to_owned());
            }
            if boolean(&row, 3)? {
                detail.push("primary key".to_owned());
            }
            let node = SchemaNode::new(
                SchemaNodeKind::Column,
                text(&row, 0)?,
                join_detail(detail),
                false,
            )?;
            if !push_node(&mut nodes, node) {
                truncated = true;
                break;
            }
        }
        if !truncated {
            for row in index_rows {
                let definition = optional_text(&row, 1)?.unwrap_or_default();
                let detail = if definition.to_ascii_uppercase().contains(" UNIQUE ") {
                    "unique index"
                } else {
                    "index"
                };
                let node = SchemaNode::new(
                    SchemaNodeKind::Index,
                    text(&row, 0)?,
                    Some(detail.to_owned()),
                    false,
                )?;
                if !push_node(&mut nodes, node) {
                    truncated = true;
                    break;
                }
            }
        }
        truncated = truncated || column_truncated || index_truncated;
        SchemaListing::new(nodes, truncated)
    }

    async fn list_mysql(
        &self,
        request: RequestContext<'_>,
        control: &QueryControl,
        path: &SchemaPath,
    ) -> Result<SchemaListing, Error> {
        match path.depth() {
            0 => {
                let filter = if self.options.include_system {
                    ""
                } else {
                    "WHERE schema_name NOT IN \
                     ('information_schema', 'performance_schema', 'mysql', 'sys')"
                };
                let sql = format!(
                    "SELECT schema_name FROM information_schema.schemata {filter} \
                     ORDER BY schema_name LIMIT {SCHEMA_QUERY_LIMIT}"
                );
                let (rows, mut truncated) = self
                    .fetch_rows(request, control, &sql, Parameters::None)
                    .await?;
                let mut nodes = Vec::new();
                for row in rows {
                    let node = SchemaNode::new(
                        SchemaNodeKind::Database,
                        text(&row, 0)?,
                        Some("database".to_owned()),
                        true,
                    )?;
                    if !push_node(&mut nodes, node) {
                        truncated = true;
                        break;
                    }
                }
                SchemaListing::new(nodes, truncated)
            }
            1 => {
                let database = require_kind(path, 0, &[SchemaNodeKind::Database])?;
                let sql = format!(
                    "SELECT table_name, table_type FROM information_schema.tables \
                     WHERE table_schema = ? ORDER BY table_name LIMIT {SCHEMA_QUERY_LIMIT}"
                );
                let parameters = Parameters::positional(vec![Value::Text(database.to_owned())])?;
                let (rows, mut truncated) = self
                    .fetch_rows(request, control, &sql, parameters)
                    .await?;
                let mut nodes = Vec::new();
                for row in rows {
                    let kind = if text(&row, 1)?.ends_with("VIEW") {
                        SchemaNodeKind::View
                    } else {
                        SchemaNodeKind::Table
                    };
                    let node = SchemaNode::new(
                        kind,
                        text(&row, 0)?,
                        Some(if kind == SchemaNodeKind::View {
                            "view".to_owned()
                        } else {
                            "table".to_owned()
                        }),
                        true,
                    )?;
                    if !push_node(&mut nodes, node) {
                        truncated = true;
                        break;
                    }
                }
                SchemaListing::new(nodes, truncated)
            }
            2 => {
                let database = require_kind(path, 0, &[SchemaNodeKind::Database])?;
                let table = require_kind(
                    path,
                    1,
                    &[SchemaNodeKind::Table, SchemaNodeKind::View],
                )?;
                self.list_mysql_columns(request, control, database, table)
                    .await
            }
            _ => Err(Error::InvalidInput),
        }
    }

    async fn list_mysql_columns(
        &self,
        request: RequestContext<'_>,
        control: &QueryControl,
        database: &str,
        table: &str,
    ) -> Result<SchemaListing, Error> {
        let columns_sql = format!(
            "SELECT column_name, column_type, is_nullable, column_key, extra \
             FROM information_schema.columns \
             WHERE table_schema = ? AND table_name = ? \
             ORDER BY ordinal_position LIMIT {SCHEMA_QUERY_LIMIT}"
        );
        let parameters = Parameters::positional(vec![
            Value::Text(database.to_owned()),
            Value::Text(table.to_owned()),
        ])?;
        let (column_rows, column_truncated) = self
            .fetch_rows(request, control, &columns_sql, parameters)
            .await?;
        let indexes_sql = format!(
            "SELECT index_name, non_unique, seq_in_index, column_name \
             FROM information_schema.statistics \
             WHERE table_schema = ? AND table_name = ? \
             ORDER BY index_name, seq_in_index LIMIT {SCHEMA_QUERY_LIMIT}"
        );
        let parameters = Parameters::positional(vec![
            Value::Text(database.to_owned()),
            Value::Text(table.to_owned()),
        ])?;
        let (index_rows, index_truncated) = self
            .fetch_rows(request, control, &indexes_sql, parameters)
            .await?;
        let mut nodes = Vec::new();
        let mut truncated = false;
        for row in column_rows {
            let mut detail = Vec::new();
            if let Some(column_type) = optional_text(&row, 1)? {
                if !column_type.is_empty() {
                    detail.push(column_type);
                }
            }
            if optional_text(&row, 2)?.as_deref() == Some("NO") {
                detail.push("not null".to_owned());
            }
            if optional_text(&row, 3)?.as_deref() == Some("PRI") {
                detail.push("primary key".to_owned());
            }
            if let Some(extra) = optional_text(&row, 4)?
                && !extra.is_empty()
            {
                detail.push(extra);
            }
            let node = SchemaNode::new(
                SchemaNodeKind::Column,
                text(&row, 0)?,
                join_detail(detail),
                false,
            )?;
            if !push_node(&mut nodes, node) {
                truncated = true;
                break;
            }
        }
        if !truncated {
            let mut indexes: Vec<(String, bool, Vec<String>)> = Vec::new();
            for row in index_rows {
                let name = text(&row, 0)?;
                let unique = integer(&row, 1)? == 0;
                let column = optional_text(&row, 3)?;
                if let Some(existing) = indexes
                    .iter_mut()
                    .find(|(existing, _, _)| existing == &name)
                {
                    if let Some(column) = column {
                        existing.2.push(column);
                    }
                } else {
                    indexes.push((
                        name,
                        unique,
                        column.into_iter().collect::<Vec<String>>(),
                    ));
                }
            }
            for (name, unique, columns) in indexes {
                let mut detail = vec![if unique {
                    "unique index".to_owned()
                } else {
                    "index".to_owned()
                }];
                if !columns.is_empty() {
                    detail.push(format!("({})", columns.join(", ")));
                }
                let node = SchemaNode::new(
                    SchemaNodeKind::Index,
                    name,
                    join_detail(detail),
                    false,
                )?;
                if !push_node(&mut nodes, node) {
                    truncated = true;
                    break;
                }
            }
        }
        truncated = truncated || column_truncated || index_truncated;
        SchemaListing::new(nodes, truncated)
    }

    async fn list_rqlite(
        &self,
        request: RequestContext<'_>,
        control: &QueryControl,
        path: &SchemaPath,
    ) -> Result<SchemaListing, Error> {
        match path.depth() {
            0 => SchemaListing::new(
                vec![SchemaNode::new(
                    SchemaNodeKind::Database,
                    "main",
                    Some("rqlite".to_owned()),
                    true,
                )?],
                false,
            ),
            1 => {
                require_kind(path, 0, &[SchemaNodeKind::Database])?;
                self.list_sqlite_objects(request, control, None).await
            }
            2 => {
                require_kind(path, 0, &[SchemaNodeKind::Database])?;
                let table = require_kind(
                    path,
                    1,
                    &[SchemaNodeKind::Table, SchemaNodeKind::View],
                )?;
                self.list_sqlite_columns(request, control, None, table)
                    .await
            }
            _ => Err(Error::InvalidInput),
        }
    }

    async fn list_redis(
        &self,
        request: RequestContext<'_>,
        control: &QueryControl,
        path: &SchemaPath,
    ) -> Result<SchemaListing, Error> {
        if !path.is_root() {
            return Err(Error::InvalidInput);
        }
        let (rows, mut truncated) = self
            .fetch_rows(
                request,
                control,
                "SCAN 0 COUNT 512",
                Parameters::None,
            )
            .await?;
        let mut cursor = "0".to_owned();
        let mut seen = std::collections::BTreeSet::new();
        let mut nodes = Vec::new();
        for row in rows {
            cursor = text(&row, 0)?;
            if row.get(1) == Some(&Value::Null) {
                continue;
            }
            let key = schema_name(&row, 1)?;
            if !seen.insert(key.clone()) {
                continue;
            }
            let node = SchemaNode::new(SchemaNodeKind::Key, key, Some("key".to_owned()), false)?;
            if !push_node(&mut nodes, node) {
                truncated = true;
                break;
            }
        }
        if cursor != "0" {
            truncated = true;
        }
        SchemaListing::new(nodes, truncated)
    }

    async fn list_mongo(
        &self,
        request: RequestContext<'_>,
        control: &QueryControl,
        path: &SchemaPath,
    ) -> Result<SchemaListing, Error> {
        match path.depth() {
            0 => {
                let sql = r#"{"listCollections":1,"nameOnly":true}"#;
                let (rows, mut truncated) = self
                    .fetch_rows(request, control, sql, Parameters::None)
                    .await?;
                let mut nodes = Vec::new();
                for row in rows {
                    let document = first_json(&row)?;
                    let Some(name) = document.get("name").and_then(JsonValue::as_str) else {
                        continue;
                    };
                    if !self.options.include_system && name.starts_with("system.") {
                        continue;
                    }
                    let kind = document
                        .get("type")
                        .and_then(JsonValue::as_str)
                        .unwrap_or("collection")
                        .to_owned();
                    let node = SchemaNode::new(
                        SchemaNodeKind::Collection,
                        name,
                        Some(kind),
                        true,
                    )?;
                    if !push_node(&mut nodes, node) {
                        truncated = true;
                        break;
                    }
                }
                SchemaListing::new(nodes, truncated)
            }
            1 => {
                let collection = require_kind(path, 0, &[SchemaNodeKind::Collection])?;
                let sql = serde_json::json!({ "listIndexes": collection }).to_string();
                let (rows, mut truncated) = self
                    .fetch_rows(request, control, &sql, Parameters::None)
                    .await?;
                let mut nodes = Vec::new();
                for row in rows {
                    let document = first_json(&row)?;
                    let Some(name) = document.get("name").and_then(JsonValue::as_str) else {
                        continue;
                    };
                    let node = SchemaNode::new(
                        SchemaNodeKind::Index,
                        name,
                        Some("index".to_owned()),
                        false,
                    )?;
                    if !push_node(&mut nodes, node) {
                        truncated = true;
                        break;
                    }
                }
                SchemaListing::new(nodes, truncated)
            }
            _ => Err(Error::InvalidInput),
        }
    }

    async fn list_elasticsearch(
        &self,
        request: RequestContext<'_>,
        control: &QueryControl,
        path: &SchemaPath,
    ) -> Result<SchemaListing, Error> {
        if !path.is_root() {
            return Err(Error::InvalidInput);
        }
        let (rows, mut truncated) = self
            .fetch_rows(
                request,
                control,
                "GET /_cat/indices?h=index",
                Parameters::None,
            )
            .await?;
        let mut nodes = Vec::new();
        for row in rows {
            for line in text(&row, 0)?.lines() {
                let name = line.trim();
                if name.is_empty() || (!self.options.include_system && name.starts_with('.')) {
                    continue;
                }
                let node =
                    SchemaNode::new(SchemaNodeKind::Index, name, Some("index".to_owned()), false)?;
                if !push_node(&mut nodes, node) {
                    truncated = true;
                    break;
                }
            }
            if truncated {
                break;
            }
        }
        SchemaListing::new(nodes, truncated)
    }
}

impl fmt::Debug for SchemaNavigator<'_> {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter
            .debug_struct("SchemaNavigator")
            .field("engine", &self.engine)
            .field("options", &self.options)
            .finish()
    }
}

fn sqlite_schema_prefix(database: Option<&str>) -> Result<String, Error> {
    match database {
        Some(database) => Ok(format!(
            "{}.",
            quote_identifier(DatabaseEngine::Sqlite, database)?
        )),
        None => Ok(String::new()),
    }
}

fn require_kind<'a>(
    path: &'a SchemaPath,
    index: usize,
    kinds: &[SchemaNodeKind],
) -> Result<&'a str, Error> {
    let segment = path.segments().get(index).ok_or(Error::InvalidInput)?;
    if !kinds.contains(&segment.kind()) {
        return Err(Error::InvalidInput);
    }
    Ok(segment.name())
}

fn push_node(nodes: &mut Vec<SchemaNode>, node: SchemaNode) -> bool {
    if nodes.len() >= MAX_SCHEMA_NODES {
        false
    } else {
        nodes.push(node);
        true
    }
}

fn normalize_detail(detail: Option<String>) -> Option<String> {
    let detail = detail?;
    let cleaned = detail
        .chars()
        .map(|character| {
            if character.is_control() {
                ' '
            } else {
                character
            }
        })
        .collect::<String>();
    let trimmed = cleaned.trim();
    if trimmed.is_empty() {
        return None;
    }
    let mut text = trimmed.to_owned();
    if text.len() > MAX_SCHEMA_DETAIL_BYTES {
        let mut end = MAX_SCHEMA_DETAIL_BYTES;
        while !text.is_char_boundary(end) {
            end -= 1;
        }
        text.truncate(end);
    }
    Some(text)
}

fn join_detail(detail: Vec<String>) -> Option<String> {
    if detail.is_empty() {
        None
    } else {
        Some(detail.join(", "))
    }
}

fn text(row: &Row, index: usize) -> Result<String, Error> {
    match row.get(index) {
        Some(Value::Text(value)) => Ok(value.clone()),
        Some(Value::Integer(value)) => Ok(value.to_string()),
        Some(Value::Bool(value)) => Ok(value.to_string()),
        Some(Value::Real(value)) => Ok(value.to_string()),
        _ => Err(Error::Internal),
    }
}

fn optional_text(row: &Row, index: usize) -> Result<Option<String>, Error> {
    match row.get(index) {
        None | Some(Value::Null) => Ok(None),
        Some(Value::Text(value)) => Ok(Some(value.clone())),
        Some(Value::Integer(value)) => Ok(Some(value.to_string())),
        Some(Value::Bool(value)) => Ok(Some(value.to_string())),
        Some(Value::Real(value)) => Ok(Some(value.to_string())),
        Some(Value::Bytes(_)) => Err(Error::Internal),
    }
}

fn integer(row: &Row, index: usize) -> Result<i64, Error> {
    match row.get(index) {
        Some(Value::Integer(value)) => Ok(*value),
        Some(Value::Bool(value)) => Ok(if *value { 1 } else { 0 }),
        Some(Value::Text(value)) => value.parse().map_err(|_| Error::Internal),
        _ => Err(Error::Internal),
    }
}

fn boolean(row: &Row, index: usize) -> Result<bool, Error> {
    match row.get(index) {
        Some(Value::Bool(value)) => Ok(*value),
        Some(Value::Integer(value)) => Ok(*value != 0),
        Some(Value::Text(value)) => Ok(matches!(
            value.to_ascii_lowercase().as_str(),
            "t" | "true" | "yes" | "1"
        )),
        _ => Err(Error::Internal),
    }
}

fn first_json(row: &Row) -> Result<JsonValue, Error> {
    for value in row.values() {
        if let Value::Text(text) = value
            && let Ok(document) = serde_json::from_str::<JsonValue>(text)
        {
            return Ok(document);
        }
    }
    Err(Error::Internal)
}

fn schema_name(row: &Row, index: usize) -> Result<String, Error> {
    match row.get(index) {
        Some(Value::Text(value)) => Ok(value.clone()),
        Some(Value::Bytes(value)) => Ok(format!(
            "base64:{}",
            base64::engine::general_purpose::STANDARD.encode(value)
        )),
        Some(Value::Integer(value)) => Ok(value.to_string()),
        _ => Err(Error::Internal),
    }
}

#[cfg(test)]
mod tests {
    use super::super::sql::MAX_IDENTIFIER_BYTES;
    use super::*;

    #[test]
    fn schema_paths_validate_depth_and_names() {
        let root = SchemaPath::root();
        assert!(root.is_root());
        assert_eq!(root.depth(), 0);
        assert!(root.last().is_none());
        let database = root
            .push(SchemaNodeKind::Database, "main")
            .unwrap();
        let schema = database
            .push(SchemaNodeKind::Schema, "public")
            .unwrap();
        let table = schema
            .push(SchemaNodeKind::Table, "items")
            .unwrap();
        let column = table
            .push(SchemaNodeKind::Column, "id")
            .unwrap();
        assert_eq!(column.depth(), MAX_SCHEMA_DEPTH);
        assert_eq!(
            column.push(SchemaNodeKind::Index, "items_id"),
            Err(Error::InvalidInput)
        );
        assert_eq!(
            root.push(SchemaNodeKind::Table, "bad\nname"),
            Err(Error::InvalidInput)
        );
        assert_eq!(
            root.push(SchemaNodeKind::Table, "x".repeat(MAX_IDENTIFIER_BYTES + 1)),
            Err(Error::InvalidInput)
        );
        assert_eq!(
            require_kind(&table, 0, &[SchemaNodeKind::Database]).unwrap(),
            "main"
        );
        assert_eq!(
            require_kind(&table, 1, &[SchemaNodeKind::Database]),
            Err(Error::InvalidInput)
        );
    }

    #[test]
    fn schema_nodes_bound_their_detail_and_listings() {
        let node = SchemaNode::new(
            SchemaNodeKind::Column,
            "value",
            Some(format!("{}\nsecond", "x".repeat(MAX_SCHEMA_DETAIL_BYTES))),
            false,
        )
        .unwrap();
        let detail = node.detail().unwrap();
        assert!(detail.len() <= MAX_SCHEMA_DETAIL_BYTES);
        assert!(!detail.contains('\n'));
        let node =
            SchemaNode::new(SchemaNodeKind::Table, "items", Some(String::new()), true).unwrap();
        assert!(node.detail().is_none());
        assert!(node.has_children());
        assert_eq!(
            SchemaNode::new(SchemaNodeKind::Table, "", None, false),
            Err(Error::InvalidInput)
        );
        let nodes = (0..=MAX_SCHEMA_NODES)
            .map(|_| SchemaNode::new(SchemaNodeKind::Table, "items", None, false).unwrap())
            .collect();
        assert_eq!(
            SchemaListing::new(nodes, false),
            Err(Error::ResourceExhausted)
        );
        let listing = SchemaListing::new(Vec::new(), true).unwrap();
        assert!(listing.is_empty());
        assert!(listing.is_truncated());
    }

    #[test]
    fn sqlite_schema_prefix_quotes_the_database() {
        assert_eq!(sqlite_schema_prefix(None).unwrap(), "");
        assert_eq!(
            sqlite_schema_prefix(Some("a\"b")).unwrap(),
            "\"a\"\"b\"."
        );
        assert_eq!(
            sqlite_schema_prefix(Some("bad\nname")),
            Err(Error::InvalidInput)
        );
    }
}
