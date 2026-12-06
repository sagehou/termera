// SPDX-License-Identifier: GPL-3.0-only

//! Database provider contracts and the SQL adapters.
//!
//! The framework is independent of the UI. A workbench resolves a
//! [`DatabaseProfile`] to a [`DatabaseProvider`], opens a
//! [`DatabaseConnection`] for the request owner, and consumes bounded
//! [`RowPage`]s from [`RowSet::next_page`]. Credentials remain opaque
//! [`SecretRef`](termera_domain::SecretRef) values until the caller resolves
//! them through the owner-scoped secret store.
#![forbid(unsafe_code)]

mod config;
mod mysql;
mod postgresql;
mod provider;
mod query;
mod sql;
mod sqlite;
mod stream;

pub use config::{
    DatabaseEndpoint, DatabaseEngine, DatabaseProfile, DatabaseTls, MAX_HOST_BYTES,
    MAX_LABEL_BYTES, MAX_PATH_BYTES, resolve_credential,
};
pub use mysql::MysqlProvider;
pub use postgresql::PostgresProvider;
pub use provider::{DatabaseCapabilities, DatabaseConnection, DatabaseProvider, DatabaseProviders};
pub use query::{
    CANCEL_POLL_INTERVAL, CancelHandle, Column, MAX_BATCH_BYTES, MAX_BATCH_ROWS, MAX_CELL_BYTES,
    MAX_COLUMN_NAME_BYTES, MAX_COLUMNS, MAX_PARAMETER_BYTES, MAX_PARAMETER_NAME_BYTES,
    MAX_PARAMETER_TOTAL_BYTES, MAX_PARAMETERS, MAX_ROW_BYTES, MAX_SQL_BYTES, Parameters, Query,
    QueryActivity, QueryControl, QueryResult, Row, RowPage, RowSet, RowStream, UpdateResult, Value,
};
pub use sqlite::SqliteProvider;
