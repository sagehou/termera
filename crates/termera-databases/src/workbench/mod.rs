// SPDX-License-Identifier: GPL-3.0-only

//! UI-independent database workbench services.
//!
//! These services sit on top of the provider contract and cover the workflows
//! from issue #14 that do not belong to a Slint or Web view: query drafts and
//! history, bounded result grids, lazy schema navigation, typed transactions,
//! safe row mutations, and bounded CSV/JSON transfer.

mod edit;
mod editor;
mod grid;
mod schema;
mod sql;
mod transaction;
mod transfer;

pub use edit::{
    RowDelete, RowInsert, RowMutation, RowMutationOutcome, RowMutationPreview, RowOperation,
    RowUpdate,
};
pub use editor::{
    MAX_HISTORY_BYTES, MAX_HISTORY_ENTRIES, QueryDraft, QueryHistory, QueryHistoryEntry,
    QueryOutcome,
};
pub use grid::{GridPage, GridWindow, MAX_GRID_CACHED_PAGES, MAX_GRID_ROWS, ResultGrid};
pub use schema::{
    MAX_SCHEMA_DEPTH, MAX_SCHEMA_NODES, SchemaListing, SchemaNavigator, SchemaNode, SchemaNodeKind,
    SchemaOptions, SchemaPath, SchemaSegment,
};
pub use sql::SqlTable;
pub use transaction::Transaction;
pub use transfer::{
    CsvExportOptions, CsvImportOptions, CsvImportSummary, ExportSummary, JsonExportOptions,
    MAX_TRANSFER_BYTES, MAX_TRANSFER_COLUMNS, MAX_TRANSFER_ROWS, export_csv, export_json,
    import_csv,
};
